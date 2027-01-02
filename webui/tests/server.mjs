import { start, titled } from "./app.mjs";
import { after, before, describe, test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

let app, browser, origin;
before(async () => {
  app = await start("dist-server", 5197);
  ({ browser, origin } = app);
});
after(() => app?.stop());
const plan = {
  id: 3,
  name: "Dateien Büro",
  kind: "files",
  schedule: "*/20 6-18 * * 1-5",
  paths: ["/srv/daten"],
  excludes: ["*.tmp"],
  skip_volumes: null,
  keep_last: 5,
  keep_daily: 0,
  keep_weekly: 0,
  keep_monthly: 0,
  bandwidth_kbps: 777,
  use_snapshot: true,
  enabled: true,
  storage_id: 1,
  targets: ["group:Büro", "agent:2"],
};
const image = {
  ...plan,
  id: 4,
  name: "Nachts",
  kind: "image",
  schedule: "0 22 * * *",
  paths: null,
  excludes: null,
  targets: ["agent:1"],
};
const old = Math.floor(Date.now() / 1000) - 5000;
const snapshot = {
  id: "s1",
  agent_id: "2",
  hostname: "linux1",
  time: old,
  bytes: 5e9,
  new_bytes: 2e9,
  kind: "image",
  plan_name: "Nachts",
};
const answers = {
  rollouts: [{ id: 7, target: "hv01", status: "done", message: "fertig" }],
  manual: {
    html:
      '<h2 id="im-notfall">Im Notfall</h2><p><a href="#Handbuch/löschschutz">Löschschutz im Text</a></p>' +
      "<p>Zeile</p>".repeat(60) +
      '<h2 id="2-schutz">2. Schutz</h2><h3 id="löschschutz">Löschschutz</h3><ul><li>Sperrfrist</li><li>Tage</li></ul>' +
      "<p>Zeile</p>".repeat(60),
  },
  dashboard: {
    snapshots: 77,
    systems_total: 5,
    server_name: "sicherung",
    last_backup_finished: old,
    failed24: 1,
    problems: null,
    warnings: null,
  },
  agents: [
    {
      id: "1",
      hostname: "host",
      os: "windows",
      os_version: "Windows Server 2025",
      online: true,
      ips: null,
      plans: null,
      version: "1.0.1",
      update_available: true,
      vms: [
        {
          id: "a",
          name: "Guest 1",
          os: "Windows 11 Pro",
          state: "Running",
          cpus: 4,
          memory: 8e9,
        },
        { id: "b", name: "Old VM", gone: 15 },
      ],
      hypervisor: true,
      cluster_id: "CL-A",
    },
    {
      id: "2",
      hostname: "linux1",
      os: "linux",
      os_version: "Debian 13",
      online: true,
      ips: ["10.0.0.2"],
      version: "1.0.2",
    },
  ],
  storages: [1, 2].map((id) => ({
    id,
    volume_id: "shared",
    online: true,
    total: 5e12,
    free: 2e12,
    kind: "local",
    path: "/mnt/" + id,
    is_default: id === 1,
    snapshots: 3,
    name: "Ziel " + id,
  })),
  disks: {
    disks: [
      ["sda", "system", 256e9],
      ["sdb", "free", 4e12],
      ["sdc", "free", 4e12],
      ["sdd", "data", 8e12],
      ["sde", "free", 6e12, "iqn.2000-01.example:nas"],
    ].map(([name, state, size, target], i) => ({
      target: target ? { target, address: "nas:3260" } : null,
      name,
      state,
      size,
      model: "Modell " + name,
      serial: "S" + i,
      kind: "HDD",
      storages: i ? [] : [1],
      raid: null,
      smart: {
        state: "ok",
        sectors: 0,
        worn: null,
        temperature: 33,
        hours: 12345,
      },
    })),
    raids: {},
    mounted: [{ path: "/mnt/daten", fs: "ext4", free: 1e12, disks: ["sdf"] }],
    keep: [{ id: "uuid-1", label: "alt", fs: "ext4", disks: ["sdd"] }],
  },
  // `next` als Zeitstempel und als Text, je nach Stand des Servers
  plans: [
    { plan, agents: 4, guests: 0, next: old + 9000 },
    { plan: image, agents: 1, guests: 0, next: "morgen um zehn" },
  ],
  snapshots: [snapshot],
  "snapshots/s1": { volumes: [{ key: "/", label: "", bytes: 5e9 }] },
  "snapshots/s1/ls": {
    entries: [
      { name: "etc", path: "etc", type: "d", size: 0, mtime: old },
      { name: "a b.txt", path: "a b.txt", type: "f", size: 12, mtime: old },
    ],
    total: 2,
  },
  "agents/2/browse": { path: "/", parent: "", entries: [], total: 0 },
  "agents/1": { layout: null, snapshots: [], jobs: [], enrolled: old },
  "agents/2": {
    agent: {
      volumes: [
        { key: "/", disk: 0, used: 70e9 },
        { key: "/srv", disk: 0, used: 12e9 },
      ],
    },
    layout: { disks: [{ number: 0, model: "NVMe 512", size: 512e9 }] },
    hardware: {
      manufacturer: "Muster AG",
      model: "Büro 3000",
      serial: "ABC123",
      cpu: "Intel(R) Core(TM) i5-9500T CPU @ 2.20GHz",
      memory: 20 * 1024 ** 3,
    },
  },
  "vm-targets": [
    {
      agent_id: "1",
      hostname: "host",
      online: true,
      target: { kind: "hyperv", image_vm: true, switches: ["LAN"] },
    },
  ],
  vmware: [{ id: "9", name: "VC", attach_status: "success" }],
  jobs: [
    {
      id: 7,
      type: "backup",
      status: "failed",
      hostname: "linux1",
      agent_id: "2",
      percent: 3,
      started: old,
      finished: old + 60,
      message: "Netz weg",
    },
  ],
  "jobs/7": {
    id: 7,
    type: "backup",
    status: "failed",
    hostname: "linux1",
    log: "Zeile eins",
    message: "Netz weg",
  },
  "server/metrics": {
    samples: [1, 2, 3].map((i) => ({
      at: old + i * 60,
      cpu_percent: 10 * i,
      ram_used_bytes: 4e9,
      ram_total_bytes: 16e9,
      tx_bytes_per_second: 1e6,
      rx_bytes_per_second: 2e6,
      disk_read_bytes_per_second: 5e6,
      disk_write_bytes_per_second: 1.5e9,
      disk_accesses_per_second: 340,
      disk_percent: 12.4,
    })),
  },
  stats: { days: [{ day: "2026-01-02", ok: 8, failed: 1 }], zone: "CET" },
  users: [{ id: 1, name: "Prüfer", role: "admin", created: old }],
  // Antworten auf jobs und audit mit offset
  history: { total: 0, entries: [] },
  log: {
    total: 1,
    entries: [
      { id: 1, time: old, user: "Prüfer", action: "login", detail: "10.0.0.9" },
    ],
  },
  settings: { max_parallel_backups: "10", fingerprint: "AB:CD" },
  "settings/web-certificate": {},
  "server-update": { version: "9.9.9", obstacle: null, running: false },
  "server-backup": { passphrase_set: false, time: "02:00", last: null },
  "rescue-status": {
    linux_iso: true,
    can_build: true,
    built: { agent: "0.8.0+rc10" },
    agent_win: "0.8.0+rc10",
    linux_built: { agent: "0.8.0+rc9" },
    agent_linux: "0.8.0+rc10",
    pxe: { on: false, ip: null, errors: [] },
  },
};
const event = {
  id: 42,
  hostname: "TEST-SSE",
  type: "backup",
  percent: 55,
  status: "running",
  control: true,
  started: 100,
};
const flow = (name, role, run, change = {}) =>
  test(name, async () => {
    const p = await browser.newPage({
      viewport: { width: 1600, height: 900 },
    });
    p.setDefaultTimeout(10000);
    let logged = false;
    const writes = [];
    const failures = [];
    p.on("pageerror", (e) => failures.push(e.message));
    await p.route("**/api/**", (route) => {
      const req = route.request();
      const url = new URL(req.url());
      const path = url.pathname.slice(5);
      const type = url.searchParams;
      if (req.method() !== "GET") {
        assert.equal(req.headers()["x-bastion"], "1");
        writes.push([
          req.method() + " " + path + url.search,
          ["import-file", "server-update"].includes(path) &&
          req.method() === "POST"
            ? req.postData()
            : JSON.parse(req.postData() || "{}"),
        ]);
        if (path === "login") logged = true;
        if (path === "logout") logged = false;
        if (path === "users")
          return route.fulfill({
            status: 409,
            contentType: "text/plain",
            body: "benutzer existiert bereits",
          });
        if (path === "rollouts/connect" && !writes.at(-1)[1].unverified)
          return route.fulfill({
            status: 409,
            contentType: "text/plain",
            body: "zert.fehlt weist sich nicht aus",
          });
        if (
          path === "settings/test-directory" &&
          !writes.some(([, body]) => body.ldap_fingerprints)
        )
          return route.fulfill({
            status: 400,
            contentType: "text/plain",
            body: `dc1: Zertifikat nicht vertrauenswürdig, SHA-256-Fingerabdruck ${"ab".repeat(32)}`,
          });
        return route.fulfill({
          json: {
            ok: "1",
            id: "9",
            ids: [7],
            queued: 4,
            name: "jdoe@firma.example",
            role: "admin",
            code: "ABCD-1234",
            targets: [
              { target: "iqn.2000-01.example:nas", address: "nas:3260" },
            ],
            disks: ["sde"],
            commands: { linux: "curl geheim-token", windows: "agent.exe" },
          },
        });
      }
      if (!logged)
        return route.fulfill({ status: 401, body: "nicht angemeldet" });
      if (path === "events")
        return route.fulfill({
          contentType: "text/event-stream",
          body: `data: ${JSON.stringify({ type: "job", data: change.event ?? event })}\n\n`,
        });
      if (path === "me")
        return route.fulfill({
          json: { name: "Prüfer", role, version: "9.9.9", ...change.me },
        });
      if (path === "jobs" && type.get("status") === "active")
        return route.fulfill({ json: change.active ?? [] });
      const paged = type.has("offset") && { jobs: "history", audit: "log" };
      let answer = { ...answers, ...change }[paged?.[path] ?? path];
      if (typeof answer === "function") answer = answer(url);
      return answer === 404
        ? route.fulfill({ status: 404, body: "404 page not found" })
        : route.fulfill({ json: answer ?? [] });
    });
    // Bei offenem Fenster ist nur dessen Inhalt gemeint
    const click = async (name) =>
      ((await p.locator("dialog").count()) ? p.locator("dialog") : p)
        .getByRole("button", { name: titled(name) })
        .first()
        .click();
    // Menüs gehören zur Seite: erst muss das vorige Fenster zu sein
    const menu = async (label, item) => {
      await p.locator("dialog.center").waitFor({ state: "detached" });
      await click("Aktionen " + label);
      await p.getByRole("menuitem", { name: titled(item) }).click();
    };
    // Erst wenn das Fenster zu ist, gehört die Meldung zur letzten Aktion
    const said = async (text) => {
      await p.locator("dialog.center").waitFor({ state: "detached" });
      await p.locator('[role="status"]').filter({ hasText: text }).waitFor();
    };
    const page = (hash) => p.evaluate((h) => (location.hash = h), hash);
    // Der letzte schreibende Aufruf muss genau so aussehen
    const sent = (route, body) => {
      const [last, data] = writes.pop() ?? [];
      assert.equal(last, route);
      if (body) assert.deepEqual(data, body);
      return data;
    };
    try {
      await p.goto(origin);
      await p.locator("[name=name]").fill("user");
      await p.locator("[name=password]").fill("test");
      await click("Anmelden");
      await p.locator(".dashboard").waitFor();
      sent("POST login", { name: "user", password: "test" });
      await run({ p, click, menu, said, page, sent, writes });
      assert.deepEqual(writes, []);
      assert.deepEqual(failures, []);
    } finally {
      await p.close();
    }
  });

describe("Servermodus mit nachgebildeter API", { concurrency: 4 }, () => {
  flow(
    "Laufende Vorgänge behalten bei einer Meldung ihren Platz",
    "admin",
    async ({ p, page }) => {
      await page("Aktivitäten");
      const rows = p.locator(".list tbody tr");
      await rows.filter({ hasText: "55 %" }).waitFor();
      assert.match(await rows.nth(0).innerText(), /NEUER/);
      assert.match(await rows.nth(1).innerText(), /TEST-SSE/);
    },
    {
      active: [
        { ...event, id: 43, hostname: "NEUER", percent: 5 },
        { ...event, percent: 10 },
      ],
    },
  );
  flow(
    "Zusatzseiten: genau ein Reiter ist ausgewählt",
    "admin",
    async ({ p, page }) => {
      // Die Zusatzseiten bindet sonst der Server ein
      await p.route("**/ext/*", async (route) => {
        const name = new URL(route.request().url()).pathname.slice(5);
        const file = new URL(
          "../../internal/server/webext/" + name,
          import.meta.url,
        );
        await route.fulfill({
          contentType: name.endsWith(".css") ? "text/css" : "text/javascript",
          body: await readFile(file),
        });
      });
      await p.addStyleTag({ url: "/ext/ext.css" });
      await p.addScriptTag({ url: "/ext/main.js", type: "module" });
      const chosen = async (name) => {
        // Die Zusatzseiten ziehen erst im nächsten Bild nach
        const now = () =>
          p.locator('.tabs [aria-selected="true"]').allInnerTexts();
        const end = Date.now() + 5000;
        while (Date.now() < end && String(await now()) !== name)
          await p.waitForTimeout(20);
        assert.deepEqual(await now(), [name]);
      };
      const open = (name) => p.getByRole("tab", { name: titled(name) }).click();
      await page("Backups");
      for (const name of ["Tests", "Acronis-Import", "Liste", "Tests"]) {
        await open(name);
        await chosen(name);
      }
      await page("Verwaltung");
      for (const name of [
        "Agent-Verteilung",
        "Allgemein",
        "Zertifikate",
        "Rettungssysteme",
        "Zertifikate",
        "Agent-Verteilung",
        "Rettungssysteme",
      ]) {
        await open(name);
        await chosen(name);
      }
      // Eine unlesbare Antwort darf das Formular nicht sperren
      await p.route("**/api/rescue/upload", (route) =>
        route.fulfill({ contentType: "text/html", body: "<html>" }),
      );
      const form = p.locator(".ext form", {
        has: p.locator('input[type="file"]'),
      });
      await form.locator("input").setInputFiles({
        name: "a.zip",
        mimeType: "application/zip",
        buffer: Buffer.from("PK"),
      });
      const send = form.getByRole("button", { name: "Hochladen" });
      await send.click();
      await form.getByText("Unerwartete Antwort des Servers").waitFor();
      assert.ok(await send.isEnabled());
      // Darunter liegt „Allgemein“: Verworfenes darf nicht noch einmal fragen
      await open("Allgemein");
      await p.getByLabel("Gleichzeitige Backups").fill("5");
      await open("Rettungssysteme");
      await p.getByRole("button", { name: "Verwerfen", exact: true }).click();
      await chosen("Rettungssysteme");
      await open("Zertifikate");
      await chosen("Zertifikate");
      assert.equal(await p.locator("dialog").count(), 0);
    },
    {
      "rescue-status": { ...answers["rescue-status"], data_dir: "/var/lib/b" },
    },
  );
  flow(
    "Auf dem Host gelöschte VM: sichtbar, ohne Backup-Aktionen",
    "admin",
    async ({ p, click, page }) => {
      await page("Systeme");
      await p.locator("tr", { hasText: "host" }).getByText("1 VM").click();
      const row = p.locator("tr.guest", { hasText: "weg" });
      assert.match(await row.innerText(), /Gelöscht/);
      assert.equal(await row.locator("input").count(), 0);
      assert.equal(await p.locator("tr.guest").count(), 2);
      await p.getByText("Offline 1").waitFor();
      await row.getByRole("button", { name: "Aktionen weg" }).click();
      const menu = p.locator("[popover]:popover-open");
      assert.equal(
        (await menu.innerText()).trim(),
        "Wiederherstellung starten",
      );
      await menu.getByText("Wiederherstellung starten").click();
      const system = p.locator("dialog select").first();
      assert.equal(await system.inputValue(), '["1","b"]');
      assert.match(await system.innerText(), /weg \(gelöscht\)/);
    },
    {
      agents: [
        {
          id: "1",
          hostname: "host",
          os: "windows",
          ips: [],
          version: "1",
          online: true,
          vms: [
            { id: "a", name: "da", state: "Running" },
            {
              id: "b",
              name: "weg",
              state: "Running",
              gone: Date.now() / 1000 - 60,
              last_backup: 5,
            },
            { id: "c", name: "lange weg", gone: 15, last_backup: 5 },
          ],
        },
        {
          id: "2",
          hostname: "fort",
          os: "windows",
          ips: [],
          version: "1",
          online: false,
          vms: [{ id: "d", name: "x", state: "Running" }],
        },
      ],
    },
  );
  // Ältere Agents melden GiB mit Punkt
  for (const [agent, sizes] of [
    ["neuer Agent", "12,1 GB von 15,2 GB · 19,4 MB/s"],
    ["älterer Agent", "11.3 GiB von 14.2 GiB · 18.5 MiB/s"],
  ])
    flow(
      "Die Zeile unter dem Balken wiederholt keine Werte der Tabelle: " + agent,
      "operator",
      async ({ p, page }) => {
        await page("Aktivitäten");
        // Auch die Übersicht hat einen Knopf mit diesem Namen
        await p.getByRole("heading", { name: "Aktivitäten" }).waitFor();
        await p.getByRole("button", { name: "TEST-SSE" }).first().click();
        const line = p.locator("dialog .current");
        await line.waitFor();
        assert.equal(await line.innerText(), "C: · 47000 Dateien");
      },
      {
        event: {
          ...event,
          type: "restore_vm",
          bytes: 11.3 * 2 ** 30,
          total: 14.2 * 2 ** 30,
          speed: 5e6,
          message: "C: · 47000 Dateien · " + sizes,
        },
      },
    );
  flow(
    "Anzeige und Rechte eines Auditors",
    "viewer",
    async ({ p, click, page, sent }) => {
      await click("1 neue Meldung ansehen");
      await p.locator(".alerts", { hasText: "1 Backup fehl" }).waitFor();
      await page("Übersicht");
      await p.getByText("8 erfolgreich").waitFor();
      // Belegung mit Einheit, bei zwei Zielen je eine Zeile
      assert.equal(await p.locator(".disk").count(), 2);
      await p.getByText("3 TB von 5 TB").first().waitFor();
      await page("Systeme");
      await p.getByLabel("VMs von host").click();
      assert.equal(await p.locator("tr.guest").count(), 1);
      // Ohne Rechte gibt es keine Aktionen
      for (const [hash, text] of [
        ["Systeme", "linux1"],
        ["Aktivitäten", "TEST-SSE"],
        ["Aufträge", "Dateien Büro"],
        ["Backups", "linux1"],
        ["Speicher", "Ziel 1"],
        ["Verwaltung", "9.9.9"],
      ]) {
        await page(hash);
        await p.locator("main").getByText(text).first().waitFor();
        assert.equal(await p.locator("main .primary").count(), 0, hash);
      }
      assert.equal(await p.getByRole("tab").count(), 2);
      await page("Übersicht");
      await p.getByText("30 %", { exact: true }).waitFor();
      assert.equal(await p.locator(".chart").count(), 4);
      // Verwaltungsreiter bleiben auch über die Adresse gesperrt
      await page("Verwaltung/Benutzer");
      await p.getByText("9.9.9").waitFor();
      await p.getByText("Prüfer").click();
      await click("Abmelden");
      await p.locator("[name=password]").waitFor();
      sent("POST logout", {});
    },
  );
  const clock = {
    now: 1798891200,
    zone: "Etc/UTC",
    zones: ["Etc/UTC", "Europe/Berlin"],
    ntp: true,
    synchronized: true,
    own_servers: true,
    servers: [],
    source: "ntp.ubuntu.com",
    standard: "ntp.ubuntu.com",
  };
  flow(
    "Bei einer VM zählt nur der belegte Platz",
    "admin",
    async ({ p, page }) => {
      await page("Backups");
      const rows = p.locator(".list tbody tr");
      await rows.filter({ hasText: "VM-A" }).getByText("13,4 GB").waitFor();
      assert.equal(await p.getByText("628 GB").count(), 0);
      await p.getByRole("button", { name: "Größe" }).click();
      assert.match(await rows.first().innerText(), /VM-A/);
      await rows.getByRole("button", { name: "VM-A", exact: true }).click();
      const dialog = p.locator("dialog");
      await dialog.getByText("13,4 GB").waitFor();
      assert.equal(await dialog.getByText("628 GB").count(), 0);
      await dialog.getByRole("button", { name: "Wiederherstellen" }).click();
      const next = dialog.getByRole("button", { name: "Weiter" }),
        storage = p.getByLabel("Speicher auf dem Host");
      await dialog.getByText("Als neue virtuelle").click();
      await next.click();
      await storage.selectOption("voll");
      await dialog.getByText(/Auf voll sind nur 20 GB frei.*30 GB/).waitFor();
      assert.ok(await next.isDisabled());
      // Kleiner als die Platten, aber groß genug für die Daten
      await storage.selectOption("klein");
      await next.click();
      await dialog.getByText(/können auf 628 GB wachsen/).waitFor();
      assert.ok(
        await dialog
          .getByRole("button", { name: "Wiederherstellung starten" })
          .isEnabled(),
      );
    },
    {
      "snapshots/s2": {
        volumes: [{ key: "VM-A", bytes: 628458782720, used: 30e9 }],
      },
      "vm-targets": [
        {
          agent_id: "1",
          hostname: "esx",
          online: true,
          target: {
            kind: "vmware",
            image_vm: true,
            bridges: ["LAN"],
            storages: [
              { name: "klein", free: 100e9 },
              { name: "voll", free: 20e9 },
            ],
          },
        },
      ],
      snapshots: [
        { ...snapshot, bytes: 900e9 },
        {
          ...snapshot,
          id: "s2",
          kind: "vm",
          vms: ["VM-A"],
          volume: "VM-A",
          bytes: 628458782720,
          new_bytes: 13445232678,
        },
      ],
    },
  );
  flow(
    "Zeitzone, NTP-Server und Uhrzeit einstellen",
    "super",
    async ({ p, page, said, sent }) => {
      await page("Verwaltung/Allgemein");
      const block = p.locator(".block", {
        has: p.getByRole("heading", { name: "Uhrzeit", exact: true }),
      });
      const save = () =>
        block.getByRole("button", { name: "Speichern" }).click();
      await block.getByText("Abgeglichen mit ntp.ubuntu.com").waitFor();
      await block.getByLabel("Zeitzone").selectOption("Europe/Berlin");
      await block.getByLabel("NTP-Server").fill("10.0.0.1, dc1.firma.example");
      await save();
      await said("Uhrzeit gespeichert");
      sent("PUT clock", {
        zone: "Europe/Berlin",
        ntp: true,
        servers: ["10.0.0.1", "dc1.firma.example"],
        time: "",
      });
      await block.getByLabel(/automatisch abgleichen/).uncheck();
      assert.equal(await block.getByLabel("NTP-Server").count(), 0);
      await block.getByLabel("Datum und Uhrzeit").fill("2027-01-02T14:05");
      await save();
      await p.waitForFunction(
        () => !document.querySelector("input[type=datetime-local]"),
      );
      sent("PUT clock", {
        zone: "Etc/UTC",
        ntp: false,
        servers: [],
        time: "2027-01-02T14:05",
      });
    },
    { clock },
  );
  flow(
    "Uhrzeit ohne Recht zum Einstellen",
    "admin",
    async ({ p, page }) => {
      await page("Verwaltung/Allgemein");
      await p.getByText("Noch nicht abgeglichen").waitFor();
      assert.equal(await p.getByLabel("NTP-Server").count(), 0);
    },
    { clock: { ...clock, synchronized: false } },
  );
  const seen = {
    dashboard: { ...answers.dashboard, last_failed: 100, warnings: ["Alt"] },
  };
  flow(
    "Die Glocke zählt nur Meldungen, die noch niemand angesehen hat",
    "admin",
    async ({ p, click, page }) => {
      const bell = (name) => p.getByRole("button", { name, exact: true });
      const again = async (change) => {
        Object.assign(seen.dashboard, change);
        await page("Übersicht");
        await p.reload();
        await p.locator(".dashboard").waitFor();
      };
      await bell("2 neue Meldungen ansehen").click();
      await p.locator(".alerts", { hasText: "Alt" }).waitFor();
      await page("Übersicht");
      await bell("Meldungen ansehen").waitFor();
      // Noch ein Fehlschlag: dieselbe Zeile, aber neu
      await again({ failed24: 2, last_failed: 200 });
      await bell("1 neue Meldung ansehen").click();
      await p.locator(".alerts", { hasText: "2 Backups fehl" }).waitFor();
      await again({});
      await bell("Meldungen ansehen").waitFor();
      // Erledigt und später wieder da, das zählt wieder
      await again({ warnings: [] });
      await bell("Meldungen ansehen").waitFor();
      await again({ warnings: ["Alt"] });
      await bell("1 neue Meldung ansehen").waitFor();
      // Ein anderer Benutzer hat noch nichts gesehen
      await p.evaluate(() => {
        for (const k of Object.keys(localStorage))
          if (k.startsWith("seenAlerts:")) {
            localStorage["seenAlerts:andere"] = localStorage[k];
            delete localStorage[k];
          }
      });
      await again({});
      await bell("2 neue Meldungen ansehen").waitFor();
      // Alles erledigt: keine Glocke
      await again({ failed24: 0, warnings: [] });
      await p.getByText("Prüfer").waitFor();
      assert.equal(
        await p.getByRole("button", { name: /ansehen$/ }).count(),
        0,
      );
    },
    seen,
  );
  flow(
    "Älterer Server ohne Messwerte",
    "viewer",
    async ({ p, page }) => {
      // Ohne Meldungen, aber nicht jedes System hat eine Sicherung
      await page("Verwaltung/Zu erledigen");
      await p.getByText("Keine offenen Meldungen").waitFor();
      await page("Übersicht");
      await p.getByText("Speicherbelegung").waitFor();
      // Die Balken sind so breit wie ihr Bereich, auch bei kurzen Namen
      const widths = await p
        .locator(".dashboard .disks")
        .evaluate((d) =>
          [d, ...d.querySelectorAll(".bar")].map((x) => x.clientWidth),
        );
      assert.ok(widths.length > 1);
      assert.equal(new Set(widths).size, 1, String(widths));
      assert.equal(await p.getByText("Auslastung des Servers").count(), 0);
    },
    { "server/metrics": 404, dashboard: { snapshots: 77 } },
  );
  const recent = Math.floor(Date.now() / 1000) - 600;
  const calm = { ...answers.dashboard, failed24: 0 };
  flow(
    "Alles gesichert",
    "viewer",
    async ({ p, page }) => {
      await page("Verwaltung/Zu erledigen");
      await p.getByText("Alle Systeme gesichert").waitFor();
      assert.equal(await p.locator(".alerts").count(), 0);
    },
    {
      dashboard: calm,
      agents: [{ ...answers.agents[1], last_backup: recent }],
    },
  );
  // Ein Node fällt aus: die Übersicht zeigt es ohne Neuladen
  let asked = 0;
  const node = (id, more) => ({
    ...answers.agents[1],
    id,
    hostname: "node" + id,
    hypervisor: true,
    platform: "Proxmox",
    ...more,
  });
  flow(
    "Infrastruktur bleibt aktuell",
    "viewer",
    async ({ p }) => {
      const rows = p.locator(".nodes button");
      await rows.first().waitFor();
      assert.deepEqual(await rows.allInnerTexts(), [
        "PVE\n2 Nodes online",
        "node3\nOnline",
      ]);
      // Regulärer Abruf nach 10 Sekunden
      await rows
        .filter({ hasText: "1 von 2 Nodes online" })
        .waitFor({ timeout: 20000 });
      await rows.filter({ hasText: "node3" }).click();
      await p.locator("dialog").getByText("Proxmox").waitFor();
    },
    {
      // Kein Ereignis, das selbst einen vollen Abruf auslöst
      event,
      agents: () => {
        const down = ++asked > 1;
        const cluster = { cluster_id: "c1", cluster_name: "PVE" };
        return [
          node("1", cluster),
          node("2", { ...cluster, online: !down }),
          node("3"),
        ];
      },
    },
  );
  flow(
    "Neuer Server ohne Backup",
    "viewer",
    async ({ p, page }) => {
      await page("Verwaltung/Zu erledigen");
      await p.getByText("Noch kein Backup vorhanden").waitFor();
      assert.equal(await p.getByText("Alle Systeme gesichert").count(), 0);
    },
    { dashboard: { ...calm, snapshots: 0, last_backup_finished: null } },
  );
  flow(
    "Viele Meldungen",
    "viewer",
    async ({ p, page }) => {
      await page("Verwaltung/Zu erledigen");
      // Gleiche Meldungen stehen in einer Zeile
      await p
        .locator(".alerts li", { hasText: "8 Systeme ohne aktuelles Backup" })
        .getByText("3 davon noch nie gesichert")
        .waitFor();
      assert.equal(await p.locator(".alerts li").count(), 8);
    },
    {
      dashboard: {
        ...calm,
        problems: Array.from({ length: 8 }, (_, i) => ({
          id: "p" + i,
          hostname: "alt" + i,
          last_backup: i < 3 ? 0 : old,
        })),
        warnings: Array.from({ length: 7 }, (_, i) => "Hinweis " + i),
      },
    },
  );
  const done = [
    {
      id: 1,
      job_id: 21,
      time: recent,
      type: "restore_files",
      user: "Prüfer",
      source: "geklappt",
      snapshot_time: recent,
      target_host: "geklappt",
      message: "ok",
    },
    {
      id: 2,
      job_id: 3,
      time: recent,
      type: "restore_image",
      user: "Prüfer",
      source: "alt",
      source_os: "Windows 11 Pro 26H2 (26300)",
      snapshot_time: recent,
      target_host: "neu",
      message: "ok",
      report: {
        software: "Bastion-Rettungssystem",
        environment: "Windows PE 26100.1",
        target: "\\\\.\\PhysicalDrive0",
        items: ["C:"],
        bytes: 68072199145,
        hardware: {
          manufacturer: "Beispiel",
          model: "Tower 1",
          serial: "SN-NEU",
          cpu: "Intel(R) Core(TM) i5-9500T CPU @ 2.20GHz",
          memory: 21474836480,
          disks: [
            {
              name: "\\\\.\\PhysicalDrive0",
              model: "Beispiel NVMe 512GB",
              serial: "0000_0001.",
              size: 512110190592,
            },
          ],
        },
        first_boot: { time: recent, environment: "Windows 11 Pro" },
      },
      source_info: {
        name: "alt",
        current: true,
        host: { name: "wirt", kind: "Hyper-V-VM" },
        hardware: {
          model: "Tower 1",
          serial: "SN-ALT",
          memory: 21474836480,
        },
      },
    },
  ];
  flow(
    "Verlauf und Nachweis",
    "viewer",
    async ({ p, page }) => {
      // Alle abgeschlossenen Vorgänge stehen im Verlauf, auch wenn der
      // Vorgang selbst schon gelöscht ist und nur das Protokoll blieb
      await page("Aktivitäten/Verlauf");
      await p.getByRole("cell", { name: "kaputt", exact: true }).waitFor();
      // Der Titel vom Server geht vor dem Namen der Vorgangsart
      await p.getByText("3 Dateien nach kaputt zurückspielen").waitFor();
      assert.equal(
        await p.getByRole("cell", { name: "geklappt", exact: true }).count(),
        1,
      );
      await p.getByText("geklappt → geklappt").waitFor();
      await p.getByText("alt → neu · Beispiel Tower 1").waitFor();
      await p.getByRole("button", { name: "neu", exact: true }).click();
      const dialog = p.locator("dialog");
      for (const text of [
        "SN-ALT",
        "SN-NEU",
        "20 GB",
        "Datenträger 0",
        "Hyper-V-VM",
      ])
        await dialog.getByText(text).first().waitFor();
      assert.match(
        await dialog.innerText(),
        /Die Hardware der Quelle ist der Stand bei/,
      );
      if (process.env.BILD) await p.screenshot({ path: process.env.BILD });
    },
    {
      // Neben beendeten Vorgängen liefert der Server auch Nachweise, deren
      // Vorgang schon gelöscht ist
      history: {
        total: 3,
        entries: [
          ...[
            ["failed", "kaputt"],
            ["success", "geklappt"],
          ].map(([status, hostname], i) => ({
            ...answers.jobs[0],
            id: 20 + i,
            type: "restore_files",
            title: `3 Dateien nach ${hostname} zurückspielen`,
            plan_name: "",
            status,
            hostname,
            restore: status === "success" ? done[0] : undefined,
          })),
          {
            id: 3,
            type: "restore_image",
            status: "success",
            hostname: "neu",
            created: recent,
            restore: done[1],
          },
        ],
      },
      "jobs/3": 404,
    },
  );
  flow("Systeme", "admin", async ({ p, click, menu, said, page, sent }) => {
    await page("Systeme");
    await menu("linux1", "Backup starten");
    await p.locator("dialog [name=note]").fill("Vor dem Update");
    await click("Backup starten");
    await said("1 Backup eingereiht");
    sent("POST agents/2/backup", { plan_id: 0, note: "Vor dem Update" });
    await click("VMs von host");
    await menu("Guest 1", "Backup starten");
    await click("Backup starten");
    await said("1 Backup eingereiht");
    sent("POST agents/1/backup", { vms: ["Guest 1"] });
    await menu("host", "Agent aktualisieren");
    await click("Aktualisieren");
    await said("1 Agent-Update eingereiht");
    sent("POST agents/1/update");
    await menu("linux1", "System bearbeiten");
    await p.getByLabel("Gruppe").fill("Büro");
    await click("Speichern");
    await said("System gespeichert");
    sent("PATCH agents/2", { group: "Büro", machine_type: "" });
    await menu("linux1", "System bearbeiten");
    await p.getByLabel("Geräteart").selectOption("Laptop");
    await click("Speichern");
    await said("System gespeichert");
    sent("PATCH agents/2", { group: "", machine_type: "laptop" });
    // Zuweisen darf die übrigen Felder des Auftrags nicht verändern
    await menu("Guest 1", "Backup-Auftrag zuweisen");
    await click("Zuweisen");
    await said("Guest 1 zugewiesen");
    sent("PUT plans/4", { ...image, targets: ["agent:1", "vm:1:a"] });
    await menu("linux1", "System entfernen");
    await click("Entfernen");
    await said("Deinstallation eingereiht");
    sent("POST agents/2/uninstall");
    await menu("linux1", "System entfernen");
    await p.getByText("Nur den Eintrag löschen").click();
    await p.getByLabel("Auch alle Backups").check();
    await click("Entfernen");
    await said("linux1 entfernt");
    sent("DELETE agents/2?snapshots=1");
    await click("System hinzufügen");
    await p.locator(".choices").getByText("Linux").click();
    await click("Mit Befehl installieren");
    await click("Befehl erzeugen");
    await p.getByText("curl geheim-token").waitFor();
    sent("POST tokens", { label: "Linux", days: 1, uses: 1 });
    // Der Installationscode bleibt nur im Fenster
    assert.ok(
      !(await p
        .evaluate(
          () => JSON.stringify(localStorage) + JSON.stringify(sessionStorage),
        )
        .then((x) => x.includes("geheim"))),
    );
    await click("Fertig");
    assert.equal(await p.getByText("geheim-token").count(), 0);
    // Adresse, Benutzer, Passwort: den Rest macht der Server. Ohne Zertifikat
    // fragt er nach
    await click("System hinzufügen");
    await p.locator(".choices").getByText("Hyper-V").click();
    await p.locator("dialog [name=host]").fill("hv01, zert.fehlt");
    await p.locator("dialog [name=password]").fill(" geheim ");
    await click("Verbinden");
    await p.getByText("zert.fehlt weist sich nicht aus").waitFor();
    const ask = {
      role: "hyperv",
      targets: ["hv01", "zert.fehlt"],
      user: "Administrator",
      password: " geheim ",
    };
    sent("POST rollouts/connect", { ...ask, unverified: false });
    await p.locator("dialog [name=unverified]").check();
    await click("Verbinden");
    await said("hv01 ist verbunden");
    sent("POST rollouts/connect", { ...ask, unverified: true });
    await click("System hinzufügen");
    await p.locator(".choices").getByText("VMware ESXi").click();
    for (const [k, v] of Object.entries({
      name: "VC",
      host: "vc.local",
      user: "root",
      password: " geheim ",
    }))
      await p.locator(`dialog [name=${k}]`).fill(v);
    await click("Verbinden");
    await said("VC ist verbunden");
    sent("POST vmware", {
      name: "VC",
      host: "vc.local",
      user: "root",
      password: " geheim ",
      proxy: "@server",
    });
  });
  flow(
    "Aufträge und Speicher",
    "admin",
    async ({ p, click, menu, said, page, sent }) => {
      await page("Aufträge");
      await click("Nachts");
      await p.locator("dialog").getByText("morgen um zehn").waitFor();
      await p.keyboard.press("Escape");
      await p.locator("dialog").waitFor({ state: "detached" });
      const next = p.locator("dialog").getByText("Weiter", { exact: true });
      // Umbenennen lässt Pfade, Ausschlüsse, Gruppen und Cron unverändert
      await menu("Dateien Büro", "Bearbeiten");
      await p.getByLabel("Name des Auftrags").fill("Dateien neu");
      for (let i = 0; i < 6; i++) await next.click();
      await click("Änderungen speichern");
      await said("Auftrag gespeichert");
      sent("PUT plans/3", { ...plan, name: "Dateien neu" });
      await menu("Nachts", "Bearbeiten");
      await next.click();
      await p.locator("dialog").getByText("Ziel 2").click();
      for (let i = 0; i < 4; i++) await next.click();
      await click("Änderungen speichern");
      await said("Auftrag gespeichert");
      sent("PUT plans/4?move=1", { ...image, storage_id: 2 });
      await click("Auftrag erstellen");
      await p.getByLabel("Name des Auftrags").fill("Neu");
      await p.getByLabel("linux1").check();
      for (let i = 0; i < 5; i++) await next.click();
      await click("Auftrag anlegen");
      await said("Auftrag gespeichert");
      const created = sent("POST plans");
      assert.deepEqual(created.targets, ["agent:2"]);
      assert.equal(created.schedule, "0 22 * * *");
      assert.equal(created.extra, undefined);
      await menu("Nachts", "Jetzt starten");
      await click("Jetzt starten");
      await said("4 Backups eingereiht");
      sent("POST plans/4/run");
      await menu("Nachts", "Zeitplan anhalten");
      await said("Zeitplan angehalten");
      sent("PUT plans/4", { ...image, enabled: false });
      await menu("Nachts", "Löschen");
      await click("Löschen");
      await said("Auftrag gelöscht");
      sent("DELETE plans/4");
      await page("Speicher");
      await click("Speicherziel hinzufügen");
      await p.locator("dialog [name=name]").fill("Neu");
      await p.locator("dialog [name=path]").fill("/mnt/neu");
      await click("Hinzufügen");
      await said("Speicherziel angelegt");
      sent("POST storages", {
        name: "Neu",
        kind: "local",
        path: "/mnt/neu",
        username: "",
        password: "",
      });
      // Zwei gleiche leere Platten: Spiegelung ist vorgewählt
      await click("Speicherziel hinzufügen");
      await p.locator("dialog").getByText("Eingebaute Platten").click();
      await p.locator("dialog [name=name]").fill("RAID");
      await p.getByText("Spiegelung (RAID 1) · Empfohlen").waitFor();
      assert.equal(await p.getByText("Modell sda").count(), 0);
      await p.getByLabel("Dateisystem").selectOption("xfs");
      await p.getByLabel("Alle Daten auf sdb, sdc löschen").check();
      await click("Einrichten");
      await said("Speicherziel angelegt");
      sent("POST disks", {
        name: "RAID",
        level: "raid1",
        fs: "xfs",
        disks: [
          { name: "sdb", serial: "S1", size: 4e12 },
          { name: "sdc", serial: "S2", size: 4e12 },
        ],
      });
      await click("Speicherziel hinzufügen");
      await p.locator("dialog").getByText("Eingebaute Platten").click();
      await p.locator("dialog [name=name]").fill("Alt");
      await p.locator("dialog").getByText("Daten behalten").click();
      await click("Einrichten");
      await said("Speicherziel angelegt");
      sent("POST disks", { name: "Alt", keep: "uuid-1" });
      // Schon eingehängte Platte: als Ordner, ohne etwas zu löschen
      await click("Speicherziel hinzufügen");
      await p.locator("dialog").getByText("Eingebaute Platten").click();
      await p.locator("dialog [name=name]").fill("Daten");
      await p.locator("dialog").getByText("/mnt/daten").click();
      assert.equal(await p.getByText("Alle Daten auf").count(), 0);
      await click("Hinzufügen");
      await said("Speicherziel angelegt");
      sent("POST storages", {
        name: "Daten",
        kind: "local",
        path: "/mnt/daten",
        username: "",
        password: "",
      });
      // iSCSI: verbinden, dann nur dieses Laufwerk einrichten
      const nas = { target: "iqn.2000-01.example:nas", address: "nas:3260" };
      await click("Speicherziel hinzufügen");
      await p.locator("dialog").getByText("iSCSI").click();
      await p.locator("dialog [name=name]").fill("SAN");
      await p.getByLabel("Adresse des NAS").fill("nas");
      await click("Suchen");
      sent("POST iscsi/find", { address: "nas" });
      await p.getByLabel("Benutzer (CHAP)").fill("sicherung");
      await p.getByLabel("Passwort").fill("geheim");
      assert.ok(await p.getByText("Einrichten", { exact: true }).isDisabled());
      await click("Verbinden");
      await p.locator("dialog").getByText("Modell sde").waitFor();
      sent("POST iscsi/connect", {
        ...nas,
        user: "sicherung",
        password: "geheim",
      });
      assert.equal(await p.getByText("Modell sdb").count(), 0);
      await p.getByLabel("Alle Daten auf sde löschen").check();
      await click("Einrichten");
      await said("Speicherziel angelegt");
      sent("POST disks", {
        name: "SAN",
        level: "single",
        fs: "ext4",
        disks: [{ name: "sde", serial: "S4", size: 6e12 }],
      });
      await p
        .locator("main")
        .getByRole("button", { name: "Ziel 1", exact: true })
        .click();
      await p.locator("dialog").getByText("17 Monate").waitFor();
      await p.keyboard.press("Escape");
      await click("Speicherziel hinzufügen");
      await p.locator("dialog").getByText("SMB/CIFS").click();
      await p.locator("dialog [name=name]").fill("NAS");
      await p.locator("dialog [name=path]").fill("\\\\nas01\\backup");
      await p.locator("dialog [name=username]").fill("sicherung");
      await p.locator("dialog [name=password]").fill("geheim");
      await click("Hinzufügen");
      await said("Speicherziel angelegt");
      sent("POST storages", {
        name: "NAS",
        kind: "smb",
        path: "\\\\nas01\\backup",
        username: "sicherung",
        password: "geheim",
      });
      await menu("Ziel 2", "Als Standard festlegen");
      await said("Standard geändert");
      sent("PUT storages/2", { is_default: true });
    },
  );
  flow(
    "Auftrag für einzelne Ordner",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Aufträge");
      await click("Auftrag erstellen");
      const next = p.locator("dialog").getByText("Weiter", { exact: true });
      await p.getByLabel("Name des Auftrags").fill("Ordner");
      await p.getByLabel("Guest 1").check();
      await p.getByLabel("linux1").check();
      await p.locator("dialog").getByText("Einzelne Ordner").click();
      // VMs lassen sich nur ganz sichern
      assert.equal(await p.getByLabel("Guest 1").count(), 0);
      await next.click();
      assert.ok(await next.isDisabled());
      const files = p.locator("dialog .files");
      await files.getByRole("button", { name: "srv" }).click();
      await files.getByLabel("daten").check();
      await files.getByRole("button", { name: "/srv" }).click();
      await files.getByLabel("etc").check();
      for (let i = 0; i < 4; i++) await next.click();
      await click("Durchsuchen");
      // Beginnt bei den gesicherten Ordnern
      assert.equal(await files.getByRole("button").count(), 2);
      await files.getByRole("button", { name: "/srv/daten" }).click();
      await files.getByLabel("temp").check();
      await files.getByLabel("abbild.iso").check();
      await files.getByRole("button", { name: "temp" }).click();
      // Alles darunter ist schon ausgelassen
      assert.ok(await files.getByLabel("alt.log").isDisabled());
      await p.getByLabel("Pfad eingeben").fill("*.tmp");
      await p.getByLabel("Pfad eingeben").press("Enter");
      await next.click();
      await p.locator("dialog").getByText("/srv/daten, /etc").waitFor();
      await click("Auftrag anlegen");
      await said("Auftrag gespeichert");
      const made = sent("POST plans");
      assert.equal(made.kind, "files");
      assert.deepEqual(made.paths, ["/srv/daten", "/etc"]);
      assert.deepEqual(made.excludes, [
        "/srv/daten/temp/*",
        "/srv/daten/abbild.iso",
        "*.tmp",
      ]);
      assert.deepEqual(made.targets, ["agent:2"]);
    },
    {
      "agents/2/browse": (url) => {
        const path = url.searchParams.get("path") || "/";
        const [folders, files] = {
          "/": [["etc", "srv"], []],
          "/srv": [["daten"], []],
          "/srv/daten": [["temp"], ["abbild.iso"]],
          "/srv/daten/temp": [[], ["alt.log"]],
        }[path];
        return {
          path,
          parent: path === "/" ? "" : path.replace(/\/[^/]*$/, "") || "/",
          entries: [...folders, ...files].map((name) => ({
            name,
            path: path.replace(/\/$/, "") + "/" + name,
            dir: folders.includes(name),
          })),
          total: folders.length + files.length,
        };
      },
    },
  );
  flow(
    "VMware-Verbindung ändern",
    "admin",
    async ({ p, click, menu, said, page, sent }) => {
      await page("Systeme");
      await menu("esx", "Verbindung ändern");
      await p.locator("dialog").getByText("Anmeldung abgelehnt").waitFor();
      assert.equal(
        await p.locator("dialog [name=host]").inputValue(),
        "192.0.2.9",
      );
      await p.locator("dialog [name=password]").fill(" neu ");
      await p.getByLabel("Zertifikat des Hosts wurde erneuert").check();
      await click("Speichern");
      await p.locator("dialog .note.bad").getByText("Anmeldung").waitFor();
      sent("PUT vmware/9", {
        name: "esx",
        host: "192.0.2.9",
        user: "root",
        password: " neu ",
        proxy: "2",
        reset_thumbprint: true,
      });
    },
    {
      agents: [
        ...answers.agents,
        {
          id: "9",
          hostname: "esx",
          os: "vmware",
          online: true,
          proxy: "2",
          proxy_host: "linux1",
          vms: [],
        },
      ],
      vmware: [
        {
          id: "9",
          name: "esx",
          host: "192.0.2.9",
          user: "root",
          proxy: "2",
          attach_status: "failed",
          attach_message: "Anmeldung abgelehnt",
        },
      ],
    },
  );
  flow(
    "Zertifikat eines VMware-Hosts bestätigen",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Verwaltung/Zu erledigen");
      await click("Zertifikat von esx bestätigen");
      const row = p.locator("tr.system").filter({ hasText: "esx" });
      await row.getByText("Zertifikat nicht bestätigt").waitFor();
      const notes = p.locator(".notices .note");
      assert.equal(await notes.count(), 5);
      await notes.getByText("kopie (Muster AG VM)").waitFor();
      await notes.getByText("AB:AB:AB").waitFor();
      await click("Zertifikat bestätigen");
      await said("VC ist verbunden");
      sent("POST vmware/9/confirm", { thumbprint: "ab".repeat(32) });
      await click("Verlauf übernehmen");
      await click("Übernehmen");
      await said("Verlauf übernommen");
      sent("POST agents/2/merge", {});
      // Der SID-Hinweis lässt sich schließen, in den Details bleibt er
      const sid = p.locator(".notices").getByText("Dieselbe Windows-SID");
      const closeOf = (note) =>
        notes
          .filter({ has: note })
          .getByRole("button", { name: "Hinweis schließen" })
          .click();
      await closeOf(p.getByText("Dieselbe Windows-SID"));
      await sid.waitFor({ state: "detached" });
      await p.reload();
      await p.locator(".notices .note").first().waitFor();
      assert.equal(await sid.count(), 0);
      // Ebenso der Hinweis auf eine Kopie, auch bei gleichem Namen
      const copy = p.locator(".notices").getByText("ist eine Kopie von alt");
      await closeOf(p.getByText("ist eine Kopie von alt"));
      await copy.waitFor({ state: "detached" });
      await p.reload();
      await p.locator(".notices .note").first().waitFor();
      assert.equal(await copy.count(), 0);
      await p.locator("tr.system").getByText("host", { exact: true }).click();
      const detail = p.locator("dialog .note");
      await detail.getByText("Dieselbe Windows-SID haben auch").waitFor();
      assert.match(await detail.first().innerText(), /kopie/);
      await detail.getByRole("button", { name: "kopie" }).click();
      await detail.getByRole("button", { name: "host" }).waitFor();
      await p.keyboard.press("Escape");
      await p.locator("tr.system").getByText("alt", { exact: true }).click();
      await detail.getByText("Kopien dieses Systems").waitFor();
      await detail.getByRole("button", { name: "host" }).click();
      await detail.getByText("Dieses System ist eine Kopie von").waitFor();
      // Die Kopie mit derselben SID steht nur im Hinweis zur SID
      assert.equal(await detail.count(), 2);
      await detail.getByRole("button", { name: "alt" }).waitFor();
    },
    {
      "agents/1": {
        ...answers["agents/1"],
        clones: {
          clone_of: { id: "8", hostname: "alt", hardware: "Muster AG" },
          clones: [{ id: "2", hostname: "kopie", hardware: "" }],
        },
      },
      "agents/8": {
        ...answers["agents/1"],
        clones: { clones: [{ id: "1", hostname: "host", hardware: "" }] },
      },
      agents: [
        ...answers.agents,
        { id: "8", hostname: "alt", os: "linux", online: true, ips: [] },
        {
          id: "9",
          hostname: "esx",
          os: "vmware",
          online: false,
          proxy: "@server",
          vms: [],
        },
      ],
      "identity-notices": [
        {
          kind: "replaces",
          id: "2",
          hostname: "linux1",
          other: { hostname: "linux1", last_seen: old, snapshots: 4 },
        },
        {
          kind: "clone",
          id: "1",
          hostname: "host",
          time: old,
          other: { hostname: "alt" },
        },
        { kind: "unsplit", id: "2", hostname: "linux1", time: old, ips: null },
        {
          kind: "sid",
          id: "1",
          hostname: "host",
          sid: "S-1-5-21-1-2-3",
          systems: ["host", "kopie"].map((n, i) => ({
            id: String(i + 1),
            hostname: n,
            hardware: "Muster AG VM",
          })),
        },
        {
          kind: "vmware_cert",
          id: "9",
          hostname: "esx",
          address: "192.0.2.9",
          thumbprint: "ab".repeat(32),
        },
      ],
    },
  );
  flow(
    "Überwachung von außen",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Verwaltung/Benachrichtigungen");
      await p.getByText("Bearer monitor:0123456789abcdef").waitFor();
      await click("Neues Token");
      await click("Neues Token");
      await said("Einstellungen gespeichert");
      assert.match(sent("PUT settings").monitor_token, /^[0-9a-f]{32}$/);
      await click("Abschalten");
      await click("Abschalten");
      await said("Einstellungen gespeichert");
      sent("PUT settings", { monitor_token: "" });
    },
    { settings: { monitor_token: "0123456789abcdef" } },
  );
  const transfers = {
    snapshots: [{ ...snapshot, kind: "vm" }],
    "snapshots/s1": { volumes: [{ key: "VM-A", bytes: 5e9 }] },
  };
  flow(
    "Backup als Datei exportieren und importieren",
    "admin",
    async ({ p, click, page, said, sent }) => {
      const secret = "Müller geheim";
      const words = async (second) => {
        await p.locator("[name=password]").fill(secret);
        await p.locator("[name=password2]").fill(second);
      };
      await page("Backups");
      await p.getByRole("button", { name: /^Aktionen linux1/ }).click();
      await p.getByRole("menuitem", { name: "Exportieren" }).click();
      await p.getByLabel("Umfang").selectOption("VM-A");
      await words("etwas anderes");
      await click("Exportieren");
      await p.getByText("stimmen nicht überein").waitFor();
      await p.locator("dialog").getByLabel("Ziel").selectOption("folder");
      await p.locator("[name=folder]").fill("/mnt/usb");
      await words(secret);
      await click("Exportieren");
      await said("Export gestartet");
      sent("POST snapshots/s1/export", {
        passphrase: secret,
        open: false,
        volume: "VM-A",
        folder: "/mnt/usb",
      });
      await p.getByRole("button", { name: /^Aktionen linux1/ }).click();
      await p.getByRole("menuitem", { name: "Exportieren" }).click();
      await p.getByLabel("Umfang").selectOption("VM-A");
      await p.locator("dialog").getByLabel("Ziel").selectOption("folder");
      await p.locator("[name=folder]").fill("/mnt/usb");
      await p.getByLabel("Mit Passwort schützen").uncheck();
      await p.getByText("kann alle Daten darin lesen").waitFor();
      assert.equal(await p.locator("[name=password]").count(), 0);
      await click("Exportieren");
      await said("Export gestartet");
      sent("POST snapshots/s1/export", {
        passphrase: "",
        open: true,
        volume: "VM-A",
        folder: "/mnt/usb",
      });
      await click("Datei importieren");
      await p.locator("[type=file]").setInputFiles({
        name: "pc.bastion",
        mimeType: "application/octet-stream",
        buffer: Buffer.from("Inhalt der Datei"),
      });
      await p.locator("[name=password]").fill(secret);
      const asked = p.waitForRequest(/import-file/);
      await click("Importieren");
      const head = (await asked).headers()["x-bastion-passphrase"];
      assert.equal(Buffer.from(head, "base64").toString(), secret);
      await said("Backup importiert");
      sent("POST import-file?target=");
      // Vorher prüft der Server Passwort und Anfang der Datei
      sent("POST import-file?check=1");
      await click("Datei importieren");
      await p.getByLabel("Quelle").selectOption("path");
      await p.locator("[name=path]").fill("/mnt/usb/pc.bastion");
      await p.locator("[name=password]").fill(secret);
      await click("Importieren");
      await said("Import gestartet");
      sent("POST import-file?path=%2Fmnt%2Fusb%2Fpc.bastion&target=");
    },
    transfers,
  );
  flow(
    "Vorgänge und Wiederherstellung",
    "admin",
    async ({ p, click, menu, said, page, sent }) => {
      // Auslastung und Zustand der Festplatten auf der Übersicht
      await p.getByText("12 % ausgelastet · 340 IO/s").waitFor();
      await p.getByText("2 GB/s schreiben").waitFor();
      const disk = p.locator(".health > *").filter({ hasText: "Modell sdb" });
      assert.match(await disk.innerText(), /In Ordnung\s+33 °C · 17 Monate/);
      await page("Aktivitäten");
      await p.getByRole("cell", { name: "TEST-SSE", exact: true }).waitFor();
      await menu("TEST-SSE 42", "Pausieren");
      await said("Vorgang pausiert");
      sent("POST jobs/42/control", { paused: true });
      // Der nachgebildete Server kennt den Vorgang nur aus der Meldung
      const again = async () => {
        await p.reload();
        await p.getByRole("cell", { name: "TEST-SSE", exact: true }).waitFor();
      };
      await again();
      await menu("TEST-SSE 42", "Bandbreite ändern");
      await p.locator("[name=limit]").fill("100");
      await click("Übernehmen");
      await said("Bandbreite auf 100 Mbit/s begrenzt");
      sent("POST jobs/42/control", { kbps: 12207 });
      await again();
      await menu("TEST-SSE 42", "Abbrechen");
      await click("Vorgang abbrechen");
      await said("Abbruch angefordert");
      sent("POST jobs/42/cancel");
      await page("/jobs/7");
      await p.getByText("Zeile eins").waitFor();
      await click("Wiederholen");
      await said("Backup erneut eingereiht");
      sent("POST jobs/7/retry");
      await page("Backups");
      const row = p
        .locator("tbody tr")
        .first()
        .getByRole("button", { name: /^Aktionen/ });
      const item = async (name) => {
        await row.click();
        await p.getByRole("menuitem", { name: titled(name) }).click();
      };
      await item("Integrität prüfen");
      await said("Prüfung eingereiht");
      sent("POST snapshots/s1/verify");
      await item("Notiz hinzufügen");
      await p.locator("dialog [name=note]").fill(" Nach dem Umbau ");
      await click("Speichern");
      await said("Notiz gespeichert");
      sent("PUT snapshots/s1/note", { note: "Nach dem Umbau" });
      await item("Dauerhaft aufbewahren");
      await said("dauerhaft aufbewahrt");
      sent("POST snapshots/s1/keep", { keep: true });
      const next = p.locator("dialog").getByText("Weiter", { exact: true });
      await item("Wiederherstellen");
      await next.click();
      await p.getByLabel("a b.txt", { exact: true }).check();
      assert.equal(
        await p.getByLabel("a b.txt herunterladen").getAttribute("href"),
        "/api/snapshots/s1/download?vol=%2F&path=a+b.txt",
      );
      await next.click();
      // Dateien schreibt der Agent, dafür zählt das Rettungssystem nicht
      assert.equal(await p.getByText("ist nicht aktuell").count(), 0);
      await click("Wiederherstellung starten");
      await said("Wiederherstellung eingereiht");
      sent("POST snapshots/s1/restore", {
        agent_id: "2",
        volume: "/",
        paths: ["a b.txt"],
        target: "",
        overwrite: "rename",
      });
      await item("Wiederherstellen");
      await p.locator("dialog").getByText("Ganzes System").click();
      await next.click();
      await next.click();
      await p.getByText("Version 0.8.0+rc9, aktuell ist 0.8.0+rc10").waitFor();
      if (process.env.BILD) await p.screenshot({ path: process.env.BILD });
      await click("Wiederherstellung starten");
      await p.locator("output", { hasText: "ABCD-1234" }).waitFor();
      sent("POST snapshots/s1/restore-image", {
        mode: "media",
        delay_sec: 60,
        message: "",
      });
      await click("Fertig");
      await item("Wiederherstellen");
      await p.locator("dialog").getByText("Als neue virtuelle").click();
      await next.click();
      await p.getByLabel("Name der VM").waitFor();
      await p.getByLabel("VLAN dieses Netzwerks").fill("100");
      await next.click();
      await click("Wiederherstellung starten");
      await said("Wiederherstellung eingereiht");
      sent("POST snapshots/s1/restore-vm", {
        agent_id: "1",
        restore_mode: "test",
        name: "linux1-restore",
        network: "",
        start: true,
        recovery_switch: "LAN",
        recovery_vlan: 100,
        cpus: 4,
        memory_mib: 8192,
        volume: "",
      });
      await item("Löschen");
      await p.locator("dialog").getByText("endgültig löschen?").waitFor();
      await click("Endgültig löschen");
      await said("Backup gelöscht");
      sent("DELETE snapshots/s1");
    },
  );
  // Ohne Neuladen und nicht erst beim nächsten vollen Abruf nach einer Minute
  let calls = 0;
  flow(
    "Fertiges Backup erscheint sofort",
    "operator",
    async ({ p, page }) => {
      await page("Backups");
      await p.getByRole("cell", { name: "NEU-FERTIG", exact: true }).waitFor();
      await page("Aktivitäten/Verlauf");
      const row = p.locator("tbody tr", { hasText: "NEU-FERTIG" }).first();
      // Der Vorgang meldet keine Größe, sie kommt aus der Sicherung
      await row.getByRole("button").first().click();
      await p.locator("dialog").getByText("7 GB", { exact: true }).waitFor();
    },
    {
      event: {
        ...event,
        hostname: "NEU-FERTIG",
        status: "success",
        finished: 200,
        bytes: 0,
        snapshot_id: "neu",
      },
      snapshots: () =>
        ++calls > 1
          ? [
              { ...snapshot, id: "neu", hostname: "NEU-FERTIG", bytes: 7e9 },
              snapshot,
            ]
          : [snapshot],
      history: () => ({
        total: calls > 1 ? 1 : 0,
        entries:
          calls > 1
            ? [
                {
                  ...event,
                  hostname: "NEU-FERTIG",
                  status: "success",
                  finished: 200,
                  bytes: 7e9,
                },
              ]
            : [],
      }),
    },
  );
  // Der Server sucht, filtert, sortiert und blättert, der Export holt alles
  const calledWith = [];
  const lastCall = () => Object.fromEntries(calledWith.at(-1));
  const many = (entry) => (url) => {
    calledWith.push(url.searchParams);
    const [offset, limit] = ["offset", "limit"].map(
      (k) => +url.searchParams.get(k),
    );
    const total = 7003;
    return {
      total,
      entries: Array.from(
        { length: Math.max(0, Math.min(limit, total - offset)) },
        (_, i) => entry(offset + i + 1),
      ),
    };
  };
  flow(
    "Lange Listen",
    "admin",
    async ({ p, click, page }) => {
      const wait = (test) => p.waitForFunction(test);
      const lines = async () => {
        const file = p.waitForEvent("download");
        await click("CSV exportieren");
        const text = await readFile(await (await file).path(), "utf8");
        return text.split("\r\n");
      };
      await page("Aktivitäten/Verlauf");
      await p.getByText("Seite 1 von 281").waitFor();
      assert.deepEqual(lastCall(), { sort: "-time", offset: "0", limit: "25" });
      await click("Weiter");
      await p.getByRole("cell", { name: "PC-26", exact: true }).waitFor();
      assert.equal(lastCall().offset, "25");
      await click("System");
      await p.getByText("Seite 1 von 281").waitFor();
      await p.getByRole("cell", { name: "PC-1", exact: true }).waitFor();
      assert.deepEqual(lastCall(), { sort: "name", offset: "0", limit: "25" });
      await p.getByLabel("Art", { exact: true }).selectOption("Prüfungen");
      await p.getByLabel("Status").selectOption("failed");
      await p.getByPlaceholder("Filtern …").fill("starttest");
      await wait(() =>
        performance
          .getEntriesByType("resource")
          .some((e) => e.name.includes("q=starttest")),
      );
      const wish = {
        type: "verify,test_vm,storage_check",
        status: "failed",
        also: "test_vm",
        sort: "name",
        q: "starttest",
      };
      assert.deepEqual(lastCall(), { ...wish, offset: "0", limit: "25" });
      assert.equal((await lines()).length, 7004);
      assert.deepEqual(lastCall(), { ...wish, offset: "5000", limit: "5000" });
      await page("Verwaltung/Protokolle");
      await p.getByText("Seite 1 von 281").waitFor();
      await p.getByText("Netz weg").first().waitFor();
      await p.getByLabel("Nur Fehler").check();
      await p.getByLabel("Kategorie").selectOption("System");
      await wait(() =>
        performance
          .getEntriesByType("resource")
          .some((e) => e.name.includes("enroll_rejected")),
      );
      assert.equal(
        lastCall().action,
        "enroll_rejected,agent_clone,job:*,!job:restore*,!job:backup",
      );
      // Eine Kategorie ohne Fehler darf nicht alles zeigen
      await p.getByLabel("Kategorie").selectOption("Auftrag");
      await wait(() =>
        performance
          .getEntriesByType("resource")
          .some((e) => e.name.includes("action=-")),
      );
      assert.equal((await lines()).length, 7004);
    },
    {
      history: many((i) => ({
        id: i,
        type: "backup",
        status: "success",
        hostname: "PC-" + i,
        started: old,
        finished: old + 9,
      })),
      log: many((i) =>
        i % 2
          ? { id: i, time: old, user: "Eva", action: "login", detail: "x" }
          : { job: { ...answers.jobs[0], id: i } },
      ),
    },
  );
  // Eine Host-Sicherung enthält mehrere VMs: ohne Auswahl geht es nicht weiter
  flow(
    "VM aus einem Host-Backup",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Backups");
      await p
        .getByRole("button", { name: /^Aktionen/ })
        .first()
        .click();
      await p
        .getByRole("menuitem", { name: titled("Wiederherstellen") })
        .click();
      const dialog = p.locator("dialog"),
        next = dialog.getByText("Weiter", { exact: true });
      const guest = p.getByLabel("Virtuelle Maschine");
      await guest.locator("option", { hasText: "sql-01" }).waitFor({
        state: "attached",
      });
      assert.ok(await next.isDisabled());
      await guest.selectOption("sql-01");
      await next.click();
      assert.equal(
        await p.getByLabel("Name der VM").inputValue(),
        "sql-01-restore",
      );
      await next.click();
      await click("Wiederherstellung starten");
      await said("Wiederherstellung eingereiht");
      sent("POST snapshots/v1/restore-vm", {
        agent_id: "1",
        restore_mode: "test",
        name: "sql-01-restore",
        network: "",
        start: true,
        volume: "sql-01",
      });
    },
    {
      snapshots: [
        { ...snapshot, id: "v1", agent_id: "1", hostname: "host", kind: "vm" },
      ],
      "snapshots/v1": {
        volumes: [
          { key: "app-01", label: "", bytes: 5e9 },
          { key: "sql-01", label: "", bytes: 9e9 },
        ],
      },
    },
  );
  flow(
    "Systemabbild als neue VM auf ESXi",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Backups");
      await p
        .getByRole("button", { name: /^Aktionen/ })
        .first()
        .click();
      await p
        .getByRole("menuitem", { name: titled("Wiederherstellen") })
        .click();
      const dialog = p.locator("dialog"),
        next = dialog.getByText("Weiter", { exact: true });
      await dialog.getByText("Als neue virtuelle").click();
      await next.click();
      // Die SSD ist vorgewählt, auch wenn die Festplatte mehr Platz hat
      const storage = p.getByLabel("Speicher auf dem Host");
      assert.equal(await storage.inputValue(), "ssd1");
      assert.deepEqual(await storage.locator("option").allTextContents(), [
        "datastore1 · Festplatte · 500 GB frei",
        "ssd1 · SSD · 400 GB frei",
        "nas · 2 TB frei",
      ]);
      await storage.selectOption({ label: "nas · 2 TB frei" });
      // Bei ESXi steckt das VLAN in der Portgruppe
      assert.equal(await p.getByLabel("VLAN dieses Netzwerks").count(), 0);
      await p.getByText("Neue Maschine").click();
      await dialog
        .locator("label", { hasText: /^Netzwerk(?! während)/ })
        .locator("select")
        .selectOption("VM Network");
      await next.click();
      await click("Wiederherstellung starten");
      await said("Wiederherstellung eingereiht");
      sent("POST snapshots/s1/restore-vm", {
        agent_id: "9",
        restore_mode: "new",
        name: "linux1-restore",
        network: "VM Network",
        storage: "nas",
        start: true,
        recovery_switch: "VM Network",
        recovery_vlan: 0,
        cpus: 4,
        memory_mib: 8192,
        volume: "",
      });
    },
    {
      "vm-targets": [
        {
          agent_id: "9",
          hostname: "esx",
          online: true,
          target: {
            kind: "vmware",
            image_vm: true,
            bridges: ["VM Network"],
            storages: [
              { name: "datastore1", type: "VMFS", free: 5e11, ssd: false },
              { name: "ssd1", type: "VMFS", free: 4e11, ssd: true },
              { name: "nas", type: "NFS", free: 2e12 },
            ],
          },
        },
      ],
    },
  );
  flow(
    "Importiertes Backup: neue Maschine mit Netzwerk, ohne Ersetzen",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Backups");
      await p
        .getByRole("button", { name: /^Aktionen/ })
        .first()
        .click();
      await p
        .getByRole("menuitem", { name: titled("Wiederherstellen") })
        .click();
      const dialog = p.locator("dialog"),
        next = dialog.getByRole("button", { name: "Weiter" });
      await dialog.getByText("Als neue virtuelle").click();
      await next.click();
      const replace = dialog.getByRole("button", {
        name: /^Original ersetzen/,
      });
      assert.ok(await replace.isDisabled());
      await replace.getByText("Bei importierten Backups").waitFor();
      await dialog.getByRole("button", { name: /^Neue Maschine/ }).click();
      await dialog
        .locator("label", { hasText: /^Netzwerk(?! während)/ })
        .locator("select")
        .selectOption("LAN");
      await next.click();
      await click("Wiederherstellung starten");
      await said("Wiederherstellung eingereiht");
      sent("POST snapshots/s1/restore-vm", {
        agent_id: "9",
        restore_mode: "new",
        name: "linux1-restore",
        network: "LAN",
        start: true,
        recovery_switch: "LAN",
        recovery_vlan: 0,
        cpus: 4,
        memory_mib: 8192,
        volume: "",
      });
    },
    {
      snapshots: [{ ...snapshot, imported: "Acronis" }],
      "vm-targets": [
        {
          agent_id: "9",
          hostname: "hv",
          online: true,
          target: { kind: "hyperv", image_vm: true, switches: ["LAN"] },
        },
      ],
    },
  );
  flow(
    "vCenter: neue VM auf einem seiner ESXi-Hosts",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Backups");
      await p
        .getByRole("button", { name: /^Aktionen/ })
        .first()
        .click();
      await p
        .getByRole("menuitem", { name: titled("Wiederherstellen") })
        .click();
      const dialog = p.locator("dialog"),
        next = dialog.getByRole("button", { name: "Weiter" });
      await dialog.getByText("Als neue virtuelle").click();
      await next.click();
      const host = p.getByLabel("Zielhost");
      assert.deepEqual(await host.locator("option").allTextContents(), [
        "esx01 · ESXCL (nicht verfügbar)",
        "esx02 · ESXCL",
        "esx03 · ESXCL",
      ]);
      // Alle drei laufen über dasselbe vCenter, gewählt wird der Host
      await host.selectOption({ label: "esx03 · ESXCL" });
      await p.getByLabel("Speicher auf dem Host").selectOption("nfs3");
      await next.click();
      await dialog.getByText("linux1-restore auf esx03").waitFor();
      await click("Wiederherstellung starten");
      await said("Wiederherstellung eingereiht");
      sent("POST snapshots/s1/restore-vm", {
        agent_id: "vc",
        node: "host-3",
        restore_mode: "test",
        name: "linux1-restore",
        network: "",
        storage: "nfs3",
        start: true,
        recovery_switch: "LAN",
        recovery_vlan: 0,
        cpus: 4,
        memory_mib: 8192,
        volume: "",
      });
    },
    {
      "vm-targets": [1, 2, 3].map((n) => ({
        agent_id: "vc",
        node: "host-" + n,
        hostname: "esx0" + n,
        online: n > 1,
        target: {
          kind: "vmware",
          image_vm: true,
          cluster: "ESXCL",
          bridges: ["LAN"],
          storages: [{ name: "nfs" + n, type: "NFS", free: 1e12 }],
        },
      })),
    },
  );
  flow(
    "Backups eines Hosts heißen nach ihren VMs, Proxmox ist erkannt",
    "admin",
    async ({ p, page }) => {
      await page("Backups");
      const rows = p.locator("tbody tr");
      await rows.nth(1).waitFor();
      assert.match(await rows.nth(0).innerText(), /^web1, web2\s+linux1/);
      assert.match(await rows.nth(1).innerText(), /^a und 2 weitere\s+linux1/);
      await rows
        .nth(1)
        .getByRole("button", { name: "a und 2" })
        .first()
        .click();
      await p.locator("dialog").getByText("a, b, c").waitFor();
      await p.keyboard.press("Escape");
      await page("Systeme");
      await p.locator(".filters").getByText("Proxmox").waitFor();
    },
    {
      snapshots: [
        { ...snapshot, kind: "vm", vms: ["web1", "web2"] },
        { ...snapshot, id: "s2", time: 1, kind: "vm", vms: ["a", "b", "c"] },
      ],
      agents: [
        {
          ...answers.agents[0],
          os: "linux",
          os_version: "Debian 13",
        },
        ...answers.agents.slice(1),
      ],
    },
  );
  flow(
    "Kein Ziel für eine neue VM",
    "admin",
    async ({ p, page }) => {
      await page("Backups");
      await p
        .getByRole("button", { name: /^Aktionen/ })
        .first()
        .click();
      await p
        .getByRole("menuitem", { name: titled("Wiederherstellen") })
        .click();
      const dialog = p.locator("dialog");
      await dialog.getByText("Als neue virtuelle").click();
      await dialog.getByRole("button", { name: "Weiter" }).click();
      await dialog.getByText("ESXi-Host oder ein vCenter hinzu").waitFor();
    },
    { "vm-targets": [] },
  );
  flow(
    "Speicher und Arbeitsspeicher der neuen VM",
    "admin",
    async ({ p, click, said, page, sent }) => {
      await page("Backups");
      await p
        .getByRole("button", { name: /^Aktionen/ })
        .first()
        .click();
      await p
        .getByRole("menuitem", { name: titled("Wiederherstellen") })
        .click();
      const dialog = p.locator("dialog"),
        next = dialog.getByRole("button", { name: "Weiter" }),
        memory = p.getByLabel("Arbeitsspeicher (GB)");
      await dialog.getByText("Als neue virtuelle").click();
      await next.click();
      // Vorgeschlagen wird nicht mehr, als der Host übrig hat
      await dialog.getByText("Höchstens 3,5 von 8 GB").waitFor();
      assert.equal(await memory.inputValue(), "3.5");
      await memory.fill("4");
      await dialog.getByText("Zu viel Arbeitsspeicher für hv.").waitFor();
      assert.ok(await next.isDisabled());
      await memory.fill("3");
      await p.getByLabel("Speicher auf dem Host").selectOption("E:\\Hyper-V");
      await dialog.getByText(/Auf E:\\Hyper-V sind nur 1 KB frei/).waitFor();
      assert.ok(await next.isDisabled());
      await p.getByLabel("Speicher auf dem Host").selectOption("D:\\Hyper-V");
      await next.click();
      await dialog.getByText("D:\\Hyper-V").waitFor();
      await click("Wiederherstellung starten");
      await said("Wiederherstellung eingereiht");
      sent("POST snapshots/s1/restore-vm", {
        agent_id: "9",
        restore_mode: "test",
        name: "linux1-restore",
        network: "",
        storage: "D:\\Hyper-V",
        start: true,
        recovery_switch: "LAN",
        recovery_vlan: 0,
        cpus: 4,
        memory_mib: 3072,
        volume: "",
      });
    },
    {
      "vm-targets": [
        {
          agent_id: "9",
          hostname: "hv",
          online: true,
          target: {
            kind: "hyperv",
            image_vm: true,
            switches: ["LAN"],
            memory: 8 * 2 ** 30,
            memory_max: 3.6 * 2 ** 30,
            storages: [
              { name: "C:\\VMs", type: "NTFS", free: 5e11 },
              { name: "D:\\Hyper-V", type: "NTFS", free: 5e11 },
              { name: "E:\\Hyper-V", type: "NTFS", free: 1e3 },
            ],
          },
        },
      ],
    },
  );
  flow(
    "Löschen mit nur einem Administrator",
    "super",
    async ({ p, page, click, said, sent }) => {
      await page("Backups");
      await p
        .locator("tbody tr")
        .first()
        .getByRole("button", { name: /^Aktionen/ })
        .click();
      await p.getByRole("menuitem", { name: "Löschen" }).click();
      await click("Endgültig löschen");
      await said("Backup gelöscht");
      sent("DELETE snapshots/s1", {});
      await page("Verwaltung/Freigaben");
      await click("Löschschutz");
      await p.getByText("sobald es einen zweiten Administrator gibt").waitFor();
      await click("Abschalten");
      await p.getByText("Freigabe ausgeschaltet").waitFor();
      sent("PUT settings", { delete_approval: "0" });
      await p.keyboard.press("Escape");
      if (process.env.BILDER)
        for (const tab of await p.getByRole("tab").allTextContents()) {
          await page("Verwaltung/" + tab);
          await p.waitForTimeout(400);
          await p.screenshot({ path: `/tmp/v-${tab.replace(/\W/g, "")}.png` });
        }
    },
    {
      me: { delete_approval: false, approval_waits: true },
      users: [{ id: 1, name: "Prüfer", role: "super", created: old }],
    },
  );
  flow("Active Directory nur für Superadministratoren", "admin", async (t) => {
    await t.page("Verwaltung/Benutzer");
    const button = t.p.getByRole("button", { name: "Active Directory" });
    assert.ok(await button.isDisabled());
    assert.equal(
      await button.getAttribute("title"),
      "Nur für Superadministratoren",
    );
  });
  flow(
    "Freigaben, Löschschutz und Active Directory",
    "super",
    async ({ p, click, menu, said, page, sent, writes }) => {
      await page("Verwaltung/Zu erledigen");
      await p.getByText("2 Löschanträge warten auf Freigabe").waitFor();
      await page("Backups");
      const item = async (name) => {
        await p
          .locator("tbody tr")
          .first()
          .getByRole("button", { name: /^Aktionen/ })
          .click();
        return p.getByRole("menuitem", { name });
      };
      await (await item("Löschung beantragen")).click();
      await click("Löschung beantragen");
      await said("Ein zweiter Administrator muss zustimmen");
      sent("POST deletion-requests", { snapshot_id: "s1" });

      await page("Verwaltung/Freigaben");
      const row = (text) => p.locator("tbody tr", { hasText: text });
      // Den eigenen Antrag kann man nur zurückziehen
      await row("Eigener").getByText("Wartet auf zweite Person").waitFor();
      assert.equal(
        await row("Eigener")
          .getByRole("button", { name: "Genehmigen" })
          .count(),
        0,
      );
      await row("Eigener")
        .getByRole("button", { name: "Zurückziehen" })
        .click();
      await click("Zurückziehen");
      await said("Antrag zurückgezogen");
      sent("POST deletion-requests/6/reject");
      await row("Fremder").getByRole("button", { name: "Genehmigen" }).click();
      await click("Genehmigen und löschen");
      await said("Backup gelöscht");
      sent("POST deletion-requests/5/approve");

      await click("Löschschutz");
      await p.getByLabel("Neue Backups sperren für").fill("14");
      await click("Speichern");
      await p.getByText("Einstellungen gespeichert").waitFor();
      sent("PUT settings", { lock_days: "14" });
      await click("Abschalten beantragen");
      await p.getByText("Abschalten beantragt", { exact: true }).waitFor();
      sent("POST deletion-requests", { approval_off: true });
      await click("Schließen");

      await page("Verwaltung/Benutzer");
      await p.getByRole("cell", { name: "Active Directory" }).waitFor();
      await click("Aktionen Prüfer");
      assert.ok(
        await p.getByRole("menuitem", { name: "Entfernen" }).isDisabled(),
      );
      await p.keyboard.press("Escape");
      await menu("lokal", "Rolle ändern");
      await p.locator("dialog select").selectOption("admin");
      await click("Ändern");
      await said("Rolle geändert");
      sent("PUT users/3", { role: "admin" });
      await click("Active Directory");
      await p.getByLabel("Gruppe der Administratoren").fill("Backup-Admins");
      await click("Speichern");
      await p.getByText("Einstellungen gespeichert").waitFor();
      sent("PUT settings", { ad_group_admin: "Backup-Admins" });
      await p.getByLabel("Benutzername").fill("jdoe");
      await p.locator("dialog [name=password]").fill("geheim");
      await click("Testen");
      const account = { name: "jdoe", password: "geheim" };
      await p.getByText("ab".repeat(32)).waitFor();
      sent("POST settings/test-directory", account);
      // Die Frage liegt unter dem Formular und muss trotzdem zu sehen sein
      const ask = await p
        .getByRole("button", { name: "Zertifikat vertrauen" })
        .boundingBox();
      const frame = await p.locator("dialog").boundingBox();
      assert.ok(ask.y + ask.height <= frame.y + frame.height, "sichtbar");
      if (process.env.BILDER) await p.screenshot({ path: "/tmp/z-ad.png" });
      await click("Zertifikat vertrauen");
      await p.getByText("jdoe@firma.example darf sich anmelden").waitFor();
      sent("POST settings/test-directory", account);
      sent("PUT settings", { ldap_fingerprints: "ab".repeat(32) });
      assert.deepEqual(writes, []);
    },
    {
      me: { delete_approval: true },
      users: [
        { id: 1, name: "Prüfer", role: "super", created: old, source: "" },
        {
          id: 2,
          name: "jdoe@firma.example",
          role: "admin",
          created: old,
          source: "ad",
        },
        { id: 3, name: "lokal", role: "viewer", created: old, source: "" },
      ],
      settings: { ad_domain: "firma.example", ad_server: "dc1.firma.example" },
      "deletion-requests": [
        ["Eigener", 6, true],
        ["Fremder", 5, false],
      ].map(([title, id, own]) => ({
        id,
        title,
        own,
        kind: "snapshot",
        user: own ? "Prüfer" : "jdoe@firma.example",
        time: old,
        state: "open",
      })),
    },
  );
  flow(
    "Gesperrtes Backup und Restore-Operator",
    "restore",
    async ({ p, click, page }) => {
      await page("Backups");
      const open = () =>
        p
          .getByRole("button", { name: /^Aktionen/ })
          .first()
          .click();
      await open();
      const names = await p.getByRole("menuitem").allInnerTexts();
      assert.deepEqual(
        names.map((n) => n.trim()),
        ["Wiederherstellen", "Integrität prüfen", "Exportieren"],
      );
      await p.getByRole("menuitem", { name: "Wiederherstellen" }).click();
      // Ganze Systeme darf diese Rolle ebenfalls zurückspielen
      const whole = p.locator("dialog button", { hasText: "Ganzes System" });
      await whole.waitFor();
      assert.ok(await whole.isEnabled());
      await click("Schließen");
      await p.locator("tbody button").first().click();
      await p.getByText("Löschen gesperrt bis").waitFor();
    },
    { snapshots: [{ ...snapshot, locked_until: 4e9 }] },
  );
  flow("Handbuch", "viewer", async ({ p, page }) => {
    // Die Suche oben findet auch Text aus dem Handbuch und führt dorthin
    await p.getByPlaceholder("Suchen", { exact: true }).fill("sperrfrist");
    const hit = p.getByRole("option", { name: /^Handbuch · Löschschutz/ });
    // Der Ausschnitt darf nicht über die Liste hinausragen
    const [text, list] = await Promise.all(
      [hit.locator("small"), p.locator(".results")].map((l) => l.boundingBox()),
    );
    assert.ok(text.x + text.width <= list.x + list.width);
    await hit.click();
    await p.locator("h1", { hasText: "Handbuch" }).waitFor();
    assert.equal(
      decodeURIComponent(new URL(p.url()).hash),
      "#Handbuch/löschschutz",
    );
    await page("Handbuch");
    await p.getByRole("heading", { name: "Im Notfall" }).waitFor();
    const top = (name) =>
      p
        .getByRole("heading", { name })
        .evaluate(
          (h) =>
            h.getBoundingClientRect().top -
            h.closest("article").getBoundingClientRect().top,
        );
    // Verweis im Text, auch ein zweites Mal
    for (let i = 0; i < 2; i++) {
      await p.locator("article").evaluate((a) => (a.scrollTop = 0));
      await p.getByRole("link", { name: "Löschschutz im Text" }).click();
      await p.waitForFunction(
        () => document.querySelector("article").scrollTop > 200,
      );
      assert.ok(Math.abs(await top("Löschschutz")) < 40);
    }
    await p
      .locator(".contents [aria-current]", { hasText: "2. Schutz" })
      .waitFor();
    await p.getByLabel("Handbuch durchsuchen").fill("sperrfrist tage");
    const hits = p.locator(".contents a");
    assert.equal(await hits.count(), 1);
    assert.match(await hits.innerText(), /Löschschutz[^]*Sperrfrist/);
    await p.getByLabel("Handbuch durchsuchen").fill("gibtesnicht");
    await p.getByText("Keine Treffer.").waitFor();
    // Gedruckt wird nur der Text, und zwar ganz
    await p.emulateMedia({ media: "print" });
    assert.equal(await p.locator("aside").isVisible(), false);
    assert.equal(await p.locator(".contents").isVisible(), false);
    assert.ok(
      await p.locator("article").evaluate((a) => a.clientHeight > 1500),
    );
  });
  flow("Verwaltung", "admin", async ({ p, click, said, page, sent }) => {
    await page("Verwaltung");
    await p.getByLabel("Gleichzeitige Backups").fill("4");
    await click("Speichern");
    await said("Einstellungen gespeichert");
    // Nur der geänderte Wert geht an den Server
    sent("PUT settings", { max_parallel_backups: "4" });
    await page("Verwaltung/Benutzer");
    await click("Benutzer anlegen");
    await p.locator("dialog [name=name]").fill("neu");
    await p.locator("dialog [name=password]").fill("nur-ein-Test-1");
    await click("Anlegen");
    // Fehlertext des Servers erscheint im Fenster
    await p.getByText("Benutzer existiert bereits").waitFor();
    sent("POST users", {
      name: "neu",
      password: "nur-ein-Test-1",
      role: "operator",
    });
    await click("Abbrechen");
    // Der Server kann sein Netzwerk nicht selbst einstellen
    await page("Verwaltung/Netzwerk");
    await p.getByLabel("Gleichzeitige Backups").waitFor();
    assert.equal(await p.getByRole("tab", { name: "Netzwerk" }).count(), 0);
    await page("Verwaltung/Zertifikate");
    await p.getByText("AB:CD").waitFor();
    await page("Verwaltung/Updates und Wartung");
    await p.getByLabel("Passphrase").fill("nur-ein-Test-1234");
    await p
      .locator("form", { hasText: "Passphrase" })
      .getByText("Speichern")
      .click();
    await said("Server-Backup gespeichert");
    sent("PUT server-backup", {
      passphrase: "nur-ein-Test-1234",
      time: "02:00",
    });
    assert.equal(
      await p
        .getByRole("link", { name: "Diagnosedaten herunterladen" })
        .getAttribute("href"),
      "/api/diagnose",
    );
    await click("Jetzt bereinigen");
    await said("Bereinigung gestartet");
    sent("POST maintenance/gc");
    await click("Rettungsmedien neu erstellen");
    await said("Rettungssystem wird gebaut");
    sent("POST rescue/build");
    // Beispieldaten dürfen im Serverbetrieb nirgends auftauchen
    for (const hash of [
      "Übersicht",
      "Systeme",
      "Aufträge",
      "Backups",
      "Aktivitäten/Verlauf",
      "Speicher",
      "Verwaltung/Protokolle",
    ]) {
      await page(hash);
      await p.locator("main .panel").first().waitFor();
      const text = await p.locator("body").innerText();
      assert.ok(!/SRV-|NAS 0|bastion-01|firma\.local|Demo/.test(text), hash);
    }
  });
  const fresh = { version: "9.9.10", sha256: "ab".repeat(32), size: 15e6 };
  const update = { version: "9.9.9", obstacle: null, running: false };
  let step = 0;
  flow(
    "Server-Update hochladen, installieren, zurück bei Fehler",
    "super",
    async ({ p, click, page, sent }) => {
      await page("Verwaltung/Updates und Wartung");
      const file = p.getByLabel("Server-Update (.deb)");
      await file.waitFor();
      step = 1;
      await file.setInputFiles({
        name: "neu.deb",
        mimeType: "application/octet-stream",
        buffer: Buffer.from("paket"),
      });
      await p.getByText(fresh.sha256).waitFor();
      sent("POST server-update", "paket");
      await click("Server aktualisieren");
      await p.getByText("Von 9.9.9 auf 9.9.10 aktualisieren?").waitFor();
      step = 2;
      await click("Aktualisieren");
      await p.getByText("Update läuft").waitFor();
      sent("POST server-update/install", { sha256: fresh.sha256 });
      // Während des Neustarts kommt keine Antwort
      await p.waitForTimeout(2500);
      await p.getByText("Update läuft").waitFor();
      step = 3;
      await p.getByText("Update auf 9.9.10 gescheitert").waitFor();
      await p.getByText("9.9.9 läuft wieder").waitFor();
      // Gelingt es, lädt die Seite mit der neuen Oberfläche neu
      step = 1;
      await page("Verwaltung/Allgemein");
      await page("Verwaltung/Updates und Wartung");
      await click("Server aktualisieren");
      step = 4;
      const again = p.waitForEvent("load");
      await click("Aktualisieren");
      await again;
      await p.getByText("Server auf 9.9.10 aktualisiert").waitFor();
      sent("POST server-update/install", { sha256: fresh.sha256 });
    },
    {
      "server-update": () =>
        [
          update,
          { ...update, uploaded: fresh },
          404,
          {
            ...update,
            last: {
              ok: false,
              from: "9.9.9",
              to: "9.9.10",
              time: old,
              message: "Version 9.9.9 läuft wieder, alle Daten sind da",
            },
          },
          {
            ...update,
            version: "9.9.10",
            last: {
              ok: true,
              from: "9.9.9",
              to: "9.9.10",
              time: old,
              message: "",
            },
          },
        ][step],
    },
  );
  const pc = { os: "windows", ips: null, plans: null, version: "1", vms: null };
  flow(
    "Mit Agent auf der Übersicht",
    "viewer",
    async ({ p }) => {
      // Alles mit eigenem Agent, nur der Host mit VMs zählt nicht mit
      await p.getByRole("button", { name: /Mit Agent/ }).click();
      await p.getByRole("button", { name: "pc1", exact: true }).waitFor();
      assert.equal(await p.locator("tr.system").count(), 3);
      assert.deepEqual(await p.locator(".section").allInnerTexts(), [
        "Mit Agent",
      ]);
      await p.getByRole("button", { name: "Alle", exact: true }).click();
      await p.getByRole("button", { name: "vm1", exact: true }).waitFor();
      assert.deepEqual(await p.locator(".section").allInnerTexts(), [
        "Einzelne Nodes",
        "Mit Agent",
      ]);
      // Je Plattform ein Filter: Host und VMs, ohne die Systeme mit Agent
      const names = p.locator(".filters button");
      assert.deepEqual((await names.allInnerTexts()).slice(0, 4), [
        "Alle",
        "Mit Agent\n3",
        "Hyper-V\n2",
        "Proxmox\n1",
      ]);
      await p.getByRole("button", { name: "Hyper-V 2" }).click();
      await p.getByRole("button", { name: "hv1", exact: true }).waitFor();
      // Die VM bleibt eingeklappt, damit alle Hosts zu sehen sind
      assert.equal(await p.locator("tr.system").count(), 1);
      await p.getByText("1 VM", { exact: true }).click();
      await p.getByRole("button", { name: "gast", exact: true }).waitFor();
      await p.getByRole("button", { name: "Proxmox 1" }).click();
      await p.getByRole("button", { name: "pve1", exact: true }).waitFor();
      assert.equal(await p.locator("tr.system").count(), 1);
      // Alte Lesezeichen führen weiter zum Filter
      await p.evaluate(() => (location.hash = "Systeme/Bare Metal"));
      await p
        .locator("[aria-pressed=true]", { hasText: "Mit Agent" })
        .waitFor();
      await p.evaluate(() => (location.hash = "Übersicht"));
      await p.getByText("2 von 3 online").waitFor();
    },
    {
      agents: [
        { ...pc, id: "1", hostname: "pc1", online: true, physical: true },
        { ...pc, id: "2", hostname: "pc2", online: false, physical: true },
        { ...pc, id: "3", hostname: "vm1", online: true, physical: false },
        {
          ...pc,
          id: "4",
          hostname: "hv1",
          online: true,
          physical: true,
          hypervisor: true,
          vms: [{ id: "g", name: "gast", state: "Running" }],
        },
        {
          ...pc,
          id: "5",
          hostname: "pve1",
          os: "linux",
          platform: "Proxmox",
          online: true,
          hypervisor: true,
        },
      ],
    },
  );
  const esx = (n, cluster, more) => ({
    id: "host-" + n,
    name: "esx0" + n,
    version: "VMware ESXi 7.0.3",
    cluster,
    cluster_id: cluster && "domain-" + cluster,
    online: true,
    maintenance: false,
    ...more,
  });
  const center = {
    ...pc,
    id: "vc",
    hostname: "vcsa",
    os: "vmware",
    os_version: "VMware vCenter Server 7.0.3",
    online: true,
    hypervisor: true,
    proxy: "@server",
    vms: [
      { id: "a", name: "web", state: "Running", node: "host-1" },
      { id: "b", name: "db", state: "Off", node: "host-1" },
      { id: "c", name: "mail", state: "Running", node: "host-3" },
    ],
  };
  const rows = (p) => p.locator("tr.section, tr.system").allInnerTexts();
  const first = async (p) =>
    (await rows(p)).map((t) => t.trim().split(/\s*[\n\t]\s*/)[0]);
  flow(
    "vCenter: Cluster mit ESXi-Hosts und ihren VMs",
    "admin",
    async ({ p, page, click, sent }) => {
      await p.getByText("ESXCL").waitFor();
      await p.getByText("2 von 3 Nodes online").waitFor();
      await page("Systeme");
      await p.getByText("esx01", { exact: true }).waitFor();
      assert.deepEqual(await first(p), ["ESXCL", "esx01", "esx02", "esx03"]);
      const row = (name) => p.locator("tr.system", { hasText: name });
      await row("esx02").getByText("Wartungsmodus").waitFor();
      await row("esx03").getByText("Nicht verbunden").waitFor();
      // Ein ESXi-Host ist kein eigenes System: weder Auswahl noch Menü
      assert.equal(
        await row("esx01").locator("input, [aria-haspopup]").count(),
        0,
      );
      await p.getByRole("button", { name: "VMs von esx01" }).click();
      assert.deepEqual(await first(p), [
        "ESXCL",
        "esx01",
        "db",
        "web",
        "esx02",
        "esx03",
      ]);
      await p.getByLabel("Seite auswählen").check();
      assert.equal(await p.locator("tr.system input:checked").count(), 2);
      await p.getByLabel("Seite auswählen").uncheck();
      await p.getByRole("button", { name: "web", exact: true }).click();
      const facts = await p.locator("dialog").innerText();
      for (const text of ["esx01", "ESXCL", "vCenter", "vcsa"])
        assert.ok(facts.includes(text), facts);
      // Gesichert wird weiter über das vCenter
      await p.locator("dialog").getByText("Backup starten").click();
      await p
        .locator("dialog")
        .last()
        .getByRole("button", { name: /Backup.*starten|Starten/ })
        .last()
        .click();
      sent("POST agents/vc/backup", { vms: ["web"] });
    },
    {
      agents: [
        {
          ...center,
          nodes: [
            esx(1, "ESXCL"),
            esx(2, "ESXCL", { maintenance: true }),
            esx(3, "ESXCL", { online: false }),
          ],
        },
      ],
    },
  );
  flow(
    "vCenter: Menü in der Überschrift",
    "admin",
    async ({ p, page }) => {
      await page("Systeme");
      await p.getByRole("button", { name: "Aktionen vcsa" }).click();
      assert.deepEqual(await p.getByRole("menuitem").allInnerTexts(), [
        "System bearbeiten",
        "Verbindung ändern",
        "System entfernen",
      ]);
      await p.keyboard.press("Escape");
      await p.getByRole("button", { name: "vcsa", exact: true }).click();
      await p.locator("dialog").getByText("esx01, esx02").waitFor();
    },
    {
      agents: [
        { ...center, vms: [], nodes: [esx(1, "ESXCL"), esx(2, "ESXCL")] },
      ],
    },
  );
  flow(
    "vCenter: zwei Cluster, Host ohne Cluster und VM ohne Host",
    "viewer",
    async ({ p, page }) => {
      await page("Systeme");
      await p.getByText("esx01", { exact: true }).waitFor();
      assert.deepEqual(await first(p), [
        "CL-A",
        "esx01",
        "CL-B",
        "esx02",
        "vcsa",
        "esx03",
        "vcsa",
      ]);
      await p.getByRole("button", { name: "VMs von vcsa" }).click();
      await p.getByRole("button", { name: "fremd", exact: true }).waitFor();
    },
    {
      agents: [
        {
          ...center,
          nodes: [esx(1, "CL-A"), esx(2, "CL-B"), esx(3, "")],
          vms: [
            ...center.vms,
            { id: "d", name: "fremd", state: "Off", node: "host-9" },
          ],
        },
      ],
    },
  );
  flow(
    "vCenter offline: Zustand der Hosts unbekannt",
    "viewer",
    async ({ p, page }) => {
      await p.getByText("0 von 2 Nodes online").waitFor();
      await page("Systeme");
      await p.locator(".vcenter").getByText("Offline").waitFor();
      assert.equal(await p.getByText("Unbekannt", { exact: true }).count(), 2);
      await p.getByRole("button", { name: /^Offline/ }).click();
      assert.deepEqual(await first(p), ["ESXCL", "esx01", "esx02"]);
    },
    {
      agents: [
        {
          ...center,
          online: false,
          vms: center.vms.slice(0, 2),
          nodes: [esx(1, "ESXCL"), esx(2, "ESXCL")],
        },
      ],
    },
  );
  flow(
    "vCenter mit älterem Agent steht als einzelner Node da",
    "viewer",
    async ({ p, page }) => {
      await page("Systeme");
      await p.getByRole("button", { name: "VMs von vcsa" }).click();
      assert.deepEqual(await first(p), [
        "Einzelne Nodes",
        "vcsa",
        "db",
        "mail",
        "web",
      ]);
    },
    { agents: [{ ...center, nodes: null }] },
  );
  flow(
    "vCenter: Suche nach Host, Cluster und VM",
    "viewer",
    async ({ p, page }) => {
      await page("Systeme");
      const find = async (q, want) => {
        await p.getByLabel("Liste filtern").fill(q);
        await p.waitForFunction(
          (n) => document.querySelectorAll("tr.system").length === n,
          want.length - 1,
        );
        assert.deepEqual(await first(p), want, q);
      };
      await find("esx07", ["ESXCL", "esx07"]);
      await find("mail", ["ESXCL", "esx03", "mail"]);
      await find(
        "esxcl",
        ["ESXCL"].concat([...Array(11)].map((_, i) => "esx0" + (i + 1))),
      );
    },
    {
      agents: [
        {
          ...center,
          nodes: [...Array(11)].map((_, i) => esx(i + 1, "ESXCL")),
        },
      ],
    },
  );
  flow("Ohne gemeldete Hardware kein leerer Abschnitt", "viewer", async (t) => {
    await t.page("Systeme");
    await t.p.getByRole("button", { name: "host", exact: true }).click();
    await t.p.locator("dialog").getByText("Noch kein Backup").waitFor();
    const text = await t.p.locator("dialog").innerText();
    assert.ok(
      !/Hardware|Nicht gemeldet|Ereignisse|IP-Adresse|–/.test(text),
      text,
    );
  });
  flow(
    "Hardware und belegter Platz eines Systems",
    "viewer",
    async ({ p, page }) => {
      await page("Systeme");
      await p.getByRole("button", { name: "linux1", exact: true }).click();
      for (const text of [
        "82 GB von 512 GB belegt",
        "Muster AG Büro 3000",
        "ABC123",
        "Intel Core i5-9500T, 2.20GHz",
        "20 GB",
      ])
        await p.locator("dialog").getByText(text, { exact: true }).waitFor();
      // Ohne gemeldete Geräteart steht nur der Zustand da, kein Strich
      assert.ok(
        !(await p.locator("dialog .summary").innerText()).includes("–"),
      );
    },
  );
  flow(
    "Server-Update ohne Paket oder ohne Recht",
    "admin",
    async ({ p, page }) => {
      await page("Verwaltung/Updates und Wartung");
      await p.getByText("nur ein Superadministrator").waitFor();
      assert.equal(await p.getByLabel("Server-Update (.deb)").count(), 0);
    },
    { "server-update": update },
  );
  const twins = ["10.0.0.7", "10.0.0.8"].map((ip, i) => ({
    ...answers.agents[1],
    id: "t" + i,
    hostname: "zwilling",
    ips: [ip],
    last_backup: old,
  }));
  flow(
    "Gleichnamige Systeme, Backups je Speicherziel und Meldung mit Reiter",
    "admin",
    async ({ p, page, click, menu }) => {
      await page("Backups");
      // Auswahl und Liste nennen bei gleichem Namen die Adresse
      await p.getByRole("button", { name: "zwilling · 10.0.0.8" }).waitFor();
      await click("Wiederherstellen");
      const names = await p
        .locator("dialog select option")
        .evaluateAll((all) => all.map((o) => o.textContent));
      assert.ok(names.includes("zwilling · 10.0.0.7"), names.join());
      assert.ok(names.includes("linux1"), names.join());
      await p.keyboard.press("Escape");
      await page("Speicher");
      await menu("Ziel 2", "Backups anzeigen");
      await p.getByRole("button", { name: "zwilling · 10.0.0.8" }).waitFor();
      assert.equal(await p.locator("tbody tr").count(), 1);
      await p.getByLabel("Speicherziel").selectOption("1");
      await p.getByRole("button", { name: "linux1", exact: true }).waitFor();
      assert.equal(await p.locator("tbody tr").count(), 1);
      await p.getByLabel("Speicherziel").selectOption("");
      await p.locator("tbody tr").nth(1).waitFor();
      await p.getByLabel("Prüfstatus").selectOption("keep");
      await p.getByText("Keine Treffer.").waitFor();
      await page("Verwaltung/Zu erledigen");
      await p.getByText(/Server-Backup ist nicht eingerichtet/).click();
      await p.getByRole("heading", { name: "Server-Backup" }).waitFor();
    },
    {
      agents: [...answers.agents, ...twins],
      snapshots: [
        { ...snapshot, storage_id: 1 },
        {
          ...snapshot,
          id: "s2",
          agent_id: "t1",
          hostname: "zwilling",
          storage_id: 2,
        },
      ],
      dashboard: {
        ...answers.dashboard,
        warnings: [
          "Das Server-Backup ist nicht eingerichtet. Unter Verwaltung → Updates und Wartung eine Passphrase festlegen.",
        ],
      },
    },
  );
  flow(
    "Ohne Verbindung eine deutsche Meldung",
    "admin",
    async ({ p, page, menu }) => {
      await page("Aufträge");
      await p.route("**/api/plans/4", (route) => route.abort());
      await menu("Nachts", "Zeitplan anhalten");
      await p
        .getByRole("status")
        .getByText("Keine Verbindung zum Server.")
        .waitFor();
    },
  );
});
