import { start, titled } from "./app.mjs";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { after, before, describe, test } from "node:test";

let app, browser, origin;
before(async () => {
  app = await start("dist", 5198);
  ({ browser, origin } = app);
});
after(() => app?.stop());
// Jeder Ablauf startet mit frischen Beispieldaten in einem eigenen Fenster
const flow = (name, hash, run) =>
  test(name, async () => {
    const p = await browser.newPage({
      viewport: { width: 1920, height: 1080 },
      colorScheme: "dark",
    });
    const errors = [];
    p.on("pageerror", (e) => errors.push(e.message));
    p.on("console", (m) => m.type() === "error" && errors.push(m.text()));
    p.on("request", (r) => {
      if (!/^(data|blob):/.test(r.url()) && !r.url().startsWith(origin))
        errors.push(r.url());
    });
    p.setDefaultTimeout(10000);
    await p.goto(origin + "#" + encodeURI(hash));
    await p.locator("main .panel").first().waitFor();
    // Bei offenem Fenster ist nur dessen Inhalt gemeint
    const area = async () =>
      (await p.locator("dialog").count()) ? p.locator("dialog") : p;
    const click = async (name) =>
      (await area())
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
    try {
      await run({ p, click, menu, said });
      assert.deepEqual(errors, []);
    } catch (e) {
      const open = await p.locator("dialog").allInnerTexts();
      if (open.length) e.message += "\nOffenes Fenster: " + open.join(" | ");
      throw e;
    } finally {
      await p.close();
    }
  });

const pages = [
  "Übersicht",
  "Systeme",
  "Speicher",
  ...["Liste", "Zeitplan"].map((t) => "Aufträge/" + t),
  "Backups",
  ...["Laufend", "Verlauf"].map((t) => "Aktivitäten/" + t),
  ...[
    "Allgemein",
    "Zu erledigen",
    "Benutzer",
    "Freigaben",
    "Protokolle",
    "Benachrichtigungen",
    "Netzwerk",
    "Zertifikate",
    "Updates und Wartung",
  ].map((t) => "Verwaltung/" + t),
];
describe("Oberfläche mit Beispieldaten", { concurrency: 4 }, () => {
  flow("Alle Seiten passen in jede Fenstergröße", "", async ({ p }) => {
    for (const [width, height] of [
      [1920, 1080],
      [1366, 768],
      [1280, 720],
    ]) {
      await p.setViewportSize({ width, height });
      for (const page of pages) {
        await p.evaluate((h) => (location.hash = h), page);
        const [name, tab] = page.split("/");
        await p.locator("nav [aria-current]", { hasText: name }).waitFor();
        if (tab)
          await p
            .getByRole("tab", { name: tab, exact: true, selected: true })
            .waitFor();
        const over = await p.evaluate(() => [
          document.documentElement.scrollWidth - innerWidth,
          document.documentElement.scrollHeight - innerHeight,
          ...[...document.querySelectorAll(".scroll,.disk,.panel")].map(
            (n) => n.scrollWidth - n.clientWidth - 1,
          ),
        ]);
        assert.ok(
          over.every((x) => x <= 0),
          `${page} läuft bei ${width} px über: ${over}`,
        );
        // Das Suchfeld darf neben den Schnellfiltern nicht verschwinden
        if (page === "Systeme") {
          const field = p.getByPlaceholder("Filtern …");
          assert.ok((await field.boundingBox()).width > 150, `${width} px`);
        }
      }
    }
  });
  flow("Übersicht", "", async ({ p, click }) => {
    // Offene Punkte stehen nicht hier, die Glocke führt dorthin
    const bell = p.getByRole("button", { name: "5 neue Meldungen ansehen" });
    await bell.waitFor();
    assert.equal(await p.locator(".alerts").count(), 0);
    assert.equal(await p.locator(".disk").count(), 4);
    assert.deepEqual(await p.locator(".nodes button").allInnerTexts(), [
      "HV-CL01\n4 Nodes online",
      "PVE-CL01\n3 Nodes online",
      "VC-CL01\n6 Nodes online",
      "Mit Agent\n40 von 42 online",
    ]);
    assert.equal(await p.locator(".columns .plot > span").count(), 60);
    await p.locator(".columns .plot > span").nth(3).hover();
    await p.locator("figcaption", { hasText: "176 erfolgreich" }).waitFor();
    await bell.click();
    await p
      .getByRole("tab", { name: "Zu erledigen", selected: true })
      .waitFor();
    assert.equal(await p.locator(".alerts li").count(), 5);
    assert.equal(await bell.count(), 0);
    await click("Übersicht");
    // Angesehen: Die Glocke bleibt, die Zahl ist weg, auch nach dem Neuladen
    for (const reload of [false, true]) {
      if (reload) await p.reload();
      await p
        .getByRole("button", { name: "Meldungen ansehen", exact: true })
        .waitFor();
      assert.equal(await p.locator("span.count").count(), 0);
      assert.ok(!(await p.title()).startsWith("("));
    }
    await p.locator(".dashboard").waitFor();
    await p.locator(".disk").first().click();
    await p.locator("dialog").getByText("/backup").waitFor();
    await p.keyboard.press("Escape");
    await p.locator("dialog").waitFor({ state: "detached" });
    // Symbol in der Seitenleiste und im Browser-Tab
    await p.locator(".brand img").evaluate((i) => i.decode());
    const icon = await p.locator('link[rel="icon"]').getAttribute("href");
    const file = await p.request.get(new URL(icon, origin).href);
    assert.match(file.headers()["content-type"], /svg/);
    // Beim Rollen bleibt Schließen da, der Dateiname steht in einer Zeile
    await p.evaluate(() => (location.hash = "Aktivitäten/Laufend"));
    await p.locator("main tbody td button").first().click();
    const line = p.locator("dialog .current");
    await line.getByText("mpcache-").waitFor();
    assert.ok((await line.boundingBox()).height < 25);
    await p.setViewportSize({ width: 1920, height: 500 });
    const rolled = await p.locator("dialog").evaluate((e) => {
      e.scrollTo(0, 200);
      return e.scrollTop;
    });
    assert.ok(rolled > 100, `${rolled} px gerollt`);
    // Klickt nur, wenn nichts darüber liegt
    await p
      .locator("dialog")
      .getByRole("button", { name: "Schließen" })
      .click({ trial: true });
    const shut = await p
      .getByRole("button", { name: "Schließen" })
      .boundingBox();
    assert.ok(shut.y > 0 && shut.y < 60, `Schließen bei ${shut.y}`);
    await p.keyboard.press("Escape");
    await p.setViewportSize({ width: 1920, height: 1080 });
    await click("Übersicht");
    await p.locator(".dashboard").waitFor();
    // Größere Fenster und die eigene Wahl vergrößern die ganze Oberfläche
    const base = () =>
      p.evaluate(() =>
        parseFloat(getComputedStyle(document.documentElement).fontSize),
      );
    const wide = await base();
    assert.ok(wide > 16.5 && wide < 17.5, `${wide} px bei 1920 px Breite`);
    await p.setViewportSize({ width: 1100, height: 720 });
    assert.ok((await base()) < 16);
    await p.setViewportSize({ width: 1920, height: 1080 });
    await p.locator(".user").click();
    await click("Größer");
    assert.ok((await base()) > wide * 1.1);
    await p.reload();
    await p.locator(".dashboard").waitFor();
    assert.ok((await base()) > wide * 1.1);
    await p.locator(".user").click();
    await p
      .getByRole("group", { name: "Anzeigegröße" })
      .getByText("Automatisch")
      .click();
    assert.equal(await base(), wide);
    await p.keyboard.press("Escape");
    await p
      .getByRole("button", { name: "Meldungen ansehen", exact: true })
      .click();
    await click("Ein Löschantrag wartet auf Freigabe");
    await p.getByRole("tab", { name: "Freigaben", selected: true }).waitFor();
    await p.goBack();
    await p.locator(".alerts").waitFor();
    await click("Übersicht");
    await p.locator(".dashboard").waitFor();
    const mode = () => p.locator("html").getAttribute("data-mode");
    // Ohne eigene Wahl folgt die Oberfläche dem Betriebssystem
    assert.equal(await mode(), "dark");
    await p.emulateMedia({ colorScheme: "light" });
    await p.waitForFunction(
      () => document.documentElement.dataset.mode === "light",
    );
    await p.locator(".user").click();
    await click("Dunkel");
    assert.equal(await mode(), "dark");
    await p.keyboard.press("Escape");
    await click("Seitenleiste ausblenden");
    await p.locator("aside").waitFor({ state: "hidden" });
    await click("Seitenleiste einblenden");
    await p.locator("aside").waitFor();
  });
  flow("Frühere Adressen", "", async ({ p }) => {
    for (const [old, page, tab] of [
      ["Sicherungen/Laufend", "Aktivitäten", "Laufend"],
      ["Sicherungen/Verlauf", "Aktivitäten", "Verlauf"],
      ["Sicherungen/Wiederherstellung", "Backups", ""],
      ["Sicherungen/Berichte", "Aktivitäten", "Verlauf"],
      ["Sicherungen/Zeitplan", "Aufträge", "Zeitplan"],
      ["Wiederherstellung", "Backups", ""],
      ["Wiederherstellung/Durchgeführt", "Aktivitäten", "Verlauf"],
      ["Wiederherstellung/Sicherungsstände", "Backups", ""],
    ]) {
      await p.evaluate((h) => (location.hash = h), old);
      await p.locator("nav [aria-current]", { hasText: page }).waitFor();
      if (tab)
        await p.getByRole("tab", { name: tab, selected: true }).waitFor();
    }
  });
  flow("Filter stehen in der Adresse", "Systeme", async ({ p, click }) => {
    const filter = p.getByPlaceholder("Filtern …"),
      rows = p.locator("tbody tr"),
      nav = (name) => p.locator("nav").getByText(name).click(),
      head = (name) => p.locator("th").getByText(name).click();
    await filter.fill("SRV-0");
    await head("Letztes Backup");
    await p.locator(".filters").getByText("Mit Agent").click();
    assert.equal(await filter.inputValue(), "SRV-0");
    assert.equal(
      decodeURIComponent(new URL(p.url()).hash),
      "#Systeme/Mit Agent?suche=SRV-0&sortierung=-Letztes+Backup",
    );
    const shown = await rows.count();
    // Als Link geöffnet zeigt die Adresse dasselbe
    const copy = await browser.newPage();
    await copy.goto(p.url());
    await copy.locator("tbody tr").first().waitFor();
    assert.equal(await copy.locator("tbody tr").count(), shown);
    await copy.close();
    await nav("Aktivitäten");
    await p.getByRole("tab", { name: "Verlauf" }).click();
    await p.getByLabel("Status").selectOption("failed");
    await head("System");
    await p.locator("th[aria-sort=ascending]", { hasText: "System" }).waitFor();
    await p.getByRole("tab", { name: "Laufend" }).click();
    await p.getByRole("tab", { name: "Verlauf" }).click();
    assert.equal(await p.getByLabel("Status").inputValue(), "failed");
    await nav("Systeme");
    assert.equal(await filter.inputValue(), "SRV-0");
    await p.locator("[aria-pressed=true]", { hasText: "Mit Agent" }).waitFor();
    // Ein zweiter Klick im Menü setzt die Seite zurück
    await nav("Systeme");
    assert.equal(await filter.inputValue(), "");
    assert.equal(new URL(p.url()).hash, "#Systeme");
  });
  flow("Sortieren", "Speicher", async ({ p }) => {
    const head = (name) => p.locator("th").getByText(name).click();
    const column = async (n) =>
      (await p.locator(`tbody td:nth-child(${n})`).allInnerTexts()).map((x) =>
        x.trim(),
      );
    const number = (x) => +x.replace(/\D/g, "");
    await head("Backups");
    const counts = (await column(3)).map(number);
    assert.ok(counts.length > 1);
    assert.deepEqual(
      counts,
      [...counts].sort((a, b) => b - a),
    );
    await p.evaluate(() => (location.hash = "Aufträge"));
    await head("Systeme");
    await head("Systeme");
    const systems = (await column(2)).map(number);
    assert.ok(systems.length > 1);
    assert.deepEqual(
      systems,
      [...systems].sort((a, b) => a - b),
    );
    await p.evaluate(() => (location.hash = "Verwaltung/Protokolle"));
    await head("Benutzer");
    await p.locator("th[aria-sort=ascending]").waitFor();
    // Die Zeilen kommen erst kurz nach dem Pfeil
    let names, sorted;
    for (let i = 0; i < 50; i++) {
      names = await column(6);
      sorted = [...names].sort(Intl.Collator("de").compare);
      if (names.join() === sorted.join()) break;
      await p.waitForTimeout(100);
    }
    assert.ok(names.length > 1);
    assert.deepEqual(names, sorted);
    // Datum und Uhrzeit bleiben in einer Zeile
    await p.setViewportSize({ width: 1440, height: 900 });
    const heights = await p.locator("td.time").evaluateAll((all) =>
      all.map((e) => {
        const range = document.createRange();
        range.selectNodeContents(e);
        return range.getClientRects().length;
      }),
    );
    assert.deepEqual(new Set(heights), new Set([1]));
  });
  flow("Ungespeicherte Eingaben", "Verwaltung", async ({ p, click, said }) => {
    const field = p.getByLabel("Gleichzeitige Backups"),
      dialog = p.locator("dialog"),
      question = dialog.filter({ hasText: "Änderungen verwerfen?" });
    const nav = (name) => p.locator("nav").getByText(name).click();
    const before = await field.inputValue();
    const url = p.url();
    await field.fill("7");
    await nav("Speicher");
    await question.getByText("Weiter bearbeiten").click();
    await dialog.waitFor({ state: "detached" });
    assert.equal(await field.inputValue(), "7");
    // Auch eine andere Adresse und „Zurück“ fragen erst nach
    await p.evaluate(() => (location.hash = "Speicher"));
    await question.waitFor();
    assert.equal(p.url(), url);
    await p.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
    assert.equal(await field.inputValue(), "7");
    assert.ok(
      await p.evaluate(
        () => !dispatchEvent(new Event("beforeunload", { cancelable: true })),
      ),
    );
    await p.evaluate(() => (location.hash = "Speicher"));
    await question.getByText("Verwerfen", { exact: true }).click();
    await p.getByText("Speicherziel hinzufügen").waitFor();
    await nav("Verwaltung");
    assert.equal(await field.inputValue(), before);
    // Gespeichertes geht ohne Nachfrage
    await field.fill("7");
    await click("Speichern");
    await said("Einstellungen gespeichert");
    await nav("Aufträge");
    await click("Auftrag erstellen");
    // Ein leerer Assistent schließt sofort
    await p.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
    await click("Auftrag erstellen");
    await p.getByLabel("Name des Auftrags").fill("Wichtig");
    for (let i = 0; i < 4; i++) {
      await p.keyboard.press("Escape");
      if (i % 2) await question.waitFor({ state: "detached" });
      else await question.waitFor();
    }
    assert.equal(
      await p.getByLabel("Name des Auftrags").inputValue(),
      "Wichtig",
    );
    await p.keyboard.press("Escape");
    await question.getByText("Verwerfen", { exact: true }).click();
    await dialog.waitFor({ state: "detached" });
    // Der Fokus steht wieder dort, wo das Fenster geöffnet wurde
    assert.equal(
      await p.evaluate(() => document.activeElement.innerText),
      "Auftrag erstellen",
    );
  });
  flow("Suche mit der Tastatur", "", async ({ p }) => {
    const search = p.getByPlaceholder("Suchen", { exact: true }),
      option = p.locator(".results [aria-selected=true]");
    const title = () => p.title();
    assert.match(await title(), /^\(\d+\) Übersicht · Bastion Backup$/);
    await search.fill("NAS");
    await option.waitFor();
    const all = await p.locator(".results [role=option]").allInnerTexts();
    assert.ok(all.some((x) => x.startsWith("Speicherziel · NAS")));
    await p.keyboard.press("ArrowUp");
    assert.equal(await option.innerText(), all.at(-1));
    await p.keyboard.press("ArrowDown");
    assert.equal(await option.innerText(), all[0]);
    const at = all.findIndex((x) => x.startsWith("Speicherziel · NAS"));
    for (let i = 0; i < at; i++) await p.keyboard.press("ArrowDown");
    await p.keyboard.press("Enter");
    await p.locator("dialog h2", { hasText: "NAS" }).waitFor();
    await p.keyboard.press("Escape");
    await p.locator("dialog").waitFor({ state: "detached" });
    assert.ok(await search.evaluate((e) => e === document.activeElement));
    await search.fill("Speicher");
    await p.keyboard.press("Enter");
    await p.waitForFunction(() => document.title.includes("Speicher"));
  });
  flow("Auslastung", "", async ({ p }) => {
    await p.waitForFunction(
      () => document.querySelector(".chart svg")?.clientWidth > 300,
    );
    assert.equal(await p.locator(".chart").count(), 4);
  });
  flow("Detailfenster", "Aufträge", async ({ p, click }) => {
    const dialog = p.locator("dialog");
    const close = async () => {
      await p.keyboard.press("Escape");
      await dialog.waitFor({ state: "detached" });
    };
    await click("Nacht-Backup");
    await dialog.getByText("Nächster Start").waitFor();
    await dialog.getByText("7 tägliche, 4 wöchentliche").waitFor();
    await close();
    await p.evaluate(() => (location.hash = "Backups"));
    await p.getByLabel("Prüfstatus").selectOption("bad");
    await p.locator("tbody tr td button").first().click();
    await dialog.getByText("Prüfsumme stimmt nicht überein").waitFor();
    await dialog.getByText("Nacht-Backup").waitFor();
    await close();
    await p.evaluate(() => (location.hash = "Speicher"));
    await click("NAS 01");
    await dialog.getByText("//nas01/backup").waitFor();
    await dialog.getByText("6 TB von 24 TB").waitFor();
  });
  flow("Sortieren", "Backups", async ({ p }) => {
    const head = (name) => p.locator("thead").getByRole("button", { name });
    const names = (cells) => p.locator(cells).allInnerTexts();
    const dir = (name) =>
      p.getByRole("columnheader", { name }).getAttribute("aria-sort");
    const sorted = (list, sign) =>
      assert.deepEqual(
        list,
        [...list].sort(
          (a, b) =>
            sign * new Intl.Collator("de", { numeric: true }).compare(a, b),
        ),
      );
    const backups = "tbody td:first-child button";
    assert.equal(await dir("Zeitpunkt"), "descending");
    const newest = await names(backups);
    await head("Zeitpunkt").click();
    assert.equal(await dir("Zeitpunkt"), "ascending");
    assert.notDeepEqual(await names(backups), newest);
    await head("System").click();
    assert.equal(await dir("Zeitpunkt"), null);
    sorted(await names(backups), 1);
    await head("System").click();
    sorted(await names(backups), -1);

    await p.evaluate(() => (location.hash = "Systeme"));
    await head("Letztes Backup").waitFor();
    const systems = "tbody tr:not(.section) .hostname > button:first-of-type";
    const first = await names("tbody tr.section");
    const before = await names(systems);
    await head("Name").click();
    assert.notDeepEqual(await names(systems), before);
    // Die Abschnitte bleiben, wo sie sind
    assert.equal((await names("tbody tr.section"))[0], first[0]);
    await head("Letztes Backup").click();
    assert.equal(await dir("Letztes Backup"), "descending");
    await head("Größe").click();
    const sizes = (await names("tr.system td:nth-child(5)")).slice(0, 4);
    const plain = sizes.map((s) => parseInt(s));
    assert(plain[0] > 0, sizes.join());
    assert.deepEqual(
      plain,
      [...plain].sort((a, b) => b - a),
    );
  });
  flow("Systeme", "Systeme", async ({ p, click, menu, said }) => {
    const filter = p.getByLabel("Liste filtern");
    await click("VMs von HV-CL01-01");
    await p.getByText("SRV-DC01", { exact: true }).waitFor();
    await click("VMs von HV-CL01-01");
    assert.equal(await p.locator("tr.guest").count(), 0);
    for (const [host, icon] of [
      ["SRV-DB01", "debian"],
      ["SRV-DC01", "windows11"],
      ["SRV-FS01", "ubuntu"],
    ]) {
      await filter.fill(host);
      const img = p
        .locator("tr.system")
        .filter({ hasText: host })
        .locator("td:nth-child(3) img");
      assert.equal(
        await img.getAttribute("src"),
        "/platforms/" + icon + ".svg",
      );
      await img.evaluate((i) => i.decode());
    }
    await filter.clear();
    for (const name of ["Proxmox", "Hyper-V", "VMware ESXi"]) {
      await filter.fill(name);
      // Die Plattform selbst steht im Detailfenster
      await p.locator("tbody .hostname button").first().click();
      assert.equal(await p.locator("dialog .platform").textContent(), name);
      await p.keyboard.press("Escape");
      await p.locator("dialog").waitFor({ state: "detached" });
    }
    await filter.clear();
    // Kein Auswahlfeld mehr, die Schnellfilter stehen links
    assert.equal(await p.getByLabel("Plattform").count(), 0);
    const [bar, quick] = await Promise.all(
      [".tools", ".tools > .filters"].map((s) =>
        p.locator(s).first().boundingBox(),
      ),
    );
    assert.ok(quick.x - bar.x < 40, "Schnellfilter links");
    assert.equal(await p.locator("tr.system").count(), 25);
    await click("Weiter");
    await click("Zurück");
    // Menü: sechs Aktionen, mit Escape schließbar, Fenster bleibt zu
    await click("Aktionen HV-CL01-01");
    assert.equal(await p.getByRole("menuitem").count(), 6);
    await p.keyboard.press("Escape");
    await p.getByRole("menu").waitFor({ state: "detached" });
    // Details über die Suche
    await p.getByPlaceholder("Suchen").fill("SRV-FS01");
    await p.keyboard.press("Enter");
    const dialog = p.locator("dialog");
    await dialog.getByText("Arbeitsspeicher").waitFor();
    await dialog.getByText("Dateiserver werktags").waitFor();
    await p.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
    await menu("HV-CL01-01", "System bearbeiten");
    await p.getByLabel("Gruppe").fill("Hosts");
    await click("Speichern");
    await said("System gespeichert");
    await filter.fill("Hosts");
    await p.locator("tr.system").first().waitFor();
    assert.equal(await p.locator("tr.system").count(), 1);
    await filter.clear();
    // Mehrfachauswahl
    await p.getByLabel("HV-CL01-01", { exact: true }).check();
    await p.getByLabel("PVE-CL01-01", { exact: true }).check();
    await p.locator(".bulk").getByText("Backup starten").click();
    await dialog.getByText("2 Systeme ausgewählt").waitFor();
    await click("Backup starten");
    await said("2 Backups eingereiht");
    await p.locator(".bulk").getByText("Auftrag zuweisen").click();
    await p.locator("dialog select").selectOption({
      label: "Vor Wartung",
    });
    await click("Zuweisen");
    await said("2 Systeme zugewiesen");
    await click("Auswahl aufheben");
    await menu("HV-CL01-01", "System entfernen");
    await dialog.getByText("11 VMs dieses Hosts").waitFor();
    await click("Entfernen");
    await said("HV-CL01-01 entfernt");
    await filter.fill("HV-CL01-01");
    await p.getByText("Keine Treffer.").waitFor();
  });
  flow("Systeme: Gruppen und Filter", "", async ({ p, click }) => {
    const rows = p.locator("tr.system"),
      dialog = p.locator("dialog");
    // Laptops melden sich erst nach ihrer Frist, die Meldung führt genau dorthin
    assert.equal(await p.getByText(/offline$/).count(), 0);
    await click("5 neue Meldungen ansehen");
    await p.getByText("NB-132 war lange nicht verbunden").click();
    await rows.filter({ hasText: "NB-132" }).getByText("Offline").waitFor();
    assert.equal(await rows.count(), 1);
    await click("Alle");
    await p.getByPlaceholder("Filtern …").fill("NB-016");
    await rows.getByText("Zuletzt verbunden vor 2 Tagen").waitFor();
    assert.equal(await rows.count(), 1);
    await rows.getByRole("button", { name: "NB-016", exact: true }).click();
    await dialog.getByText("Nicht verbunden").waitFor();
    await p.keyboard.press("Escape");
    await p.getByPlaceholder("Filtern …").fill("");
    await click("Backup überfällig 3");
    await rows.filter({ hasText: "vor 5 Tagen" }).waitFor();
    // Die nie gesicherte VM steht sichtbar unter ihrem Host
    await p.locator("tr.guest", { hasText: "Noch nie" }).waitFor();
    assert.equal(await rows.count(), 4);
    await click("Alle");
    assert.deepEqual(await p.locator(".section").allInnerTexts(), [
      "HV-CL01",
      "PVE-CL01",
      "VC-CL01",
      "Mit Agent",
    ]);
    assert.equal(await p.locator('.system img[src$="proxmox.svg"]').count(), 3);
    // Kästchen erst beim Darüberfahren
    const box = p.getByLabel("HV-CL01-01", { exact: true });
    const seen = () => box.evaluate((e) => getComputedStyle(e).opacity);
    await p.mouse.move(0, 0);
    assert.equal(await seen(), "0");
    await rows.first().hover();
    assert.equal(await seen(), "1");
    // Klick in die Zeile öffnet Details, Kästchen und Menü tun das nicht
    await box.check();
    await p.getByText("1 ausgewählt").waitFor();
    await click("Aktionen HV-CL01-01");
    await p.keyboard.press("Escape");
    assert.equal(await dialog.count(), 0);
    await rows.first().locator("td").nth(2).click();
    await dialog.getByText("Arbeitsspeicher").waitFor();
  });
  flow("System hinzufügen", "Systeme", async ({ p, click }) => {
    await click("System hinzufügen");
    assert.equal(await p.locator(".choices button").count(), 6);
    await p
      .locator(".choices img")
      .evaluateAll((imgs) => Promise.all(imgs.map((img) => img.decode())));
    for (const label of [
      "Windows",
      "Linux",
      "Windows GPO",
      "Proxmox",
      "VMware ESXi",
      "Hyper-V",
    ]) {
      await p.locator(".choices").getByText(label, { exact: true }).click();
      await p.locator("dialog [name=host]").waitFor();
      if (label !== "Hyper-V") await click("Zurück");
    }
    await p.getByLabel("Anbindung").selectOption("cluster");
    await p.locator("input[name=cluster]").fill("HV-Test");
    await p.locator("textarea[name=host]").fill("HV01\nHV02");
    await click("Demo-Cluster hinzufügen");
    await click("VMs von HV01");
    await p.getByText("HV01-VM01", { exact: true }).waitFor();
    await p.getByLabel("Liste filtern").fill("HV-Test");
    await p.getByText("HV02", { exact: true }).waitFor();
    assert.equal(await p.locator("tr.system:not(.guest)").count(), 2);
  });
  flow("Aktivitäten", "Aktivitäten", async ({ p, click, menu, said }) => {
    await menu("SRV-DB01 9101", "Pausieren");
    await said("Vorgang pausiert");
    await menu("SRV-DB01 9101", "Bandbreite ändern");
    await p.getByLabel("Höchstens (Mbit/s)").fill("250");
    await click("Übernehmen");
    await p
      .locator("tbody button", { hasText: "Nacht-Backup" })
      .first()
      .click();
    await p.locator("dialog").getByText("max. 250 Mbit/s").waitFor();
    await p.keyboard.press("Escape");
    await p.locator("dialog").waitFor({ state: "detached" });
    await menu("SRV-DB01 9101", "Abbrechen");
    await p.locator("dialog").getByText("SRV-DB01").waitFor();
    await click("Vorgang abbrechen");
    await said("Vorgang abgebrochen");
    assert.equal(await p.locator("tbody tr").count(), 4);
  });
  // Links in den Fehler-Mails des Servers
  flow("Link auf einen Vorgang", "/jobs/9100", async ({ p }) => {
    await p.locator("dialog").getByText("SRV-006").waitFor();
    await p.locator("dialog").getByText("Protokoll", { exact: true }).waitFor();
  });
  flow("Speicher", "Speicher", async ({ p, click, menu, said }) => {
    await click("Speicherziel hinzufügen");
    await p.locator("dialog").getByText("NFS", { exact: true }).click();
    await p.getByLabel("Name").fill("NAS 03");
    await p.locator("[name=path]").fill("nas03:/data");
    await click("Hinzufügen");
    await said("Speicherziel angelegt");
    await menu("NAS 03", "Als Standard festlegen");
    await said("Standard geändert");
    await menu("NAS 01", "Verbindung testen");
    await said("Verbindung erfolgreich");
    await menu("NAS 01", "Backups verschieben");
    await p.getByLabel("Neues Speicherziel").selectOption({ index: 2 });
    await click("Verschieben");
    await said("Verschieben gestartet");
    // Ziele mit Sicherungen und das Standardziel sind geschützt
    await click("Aktionen NAS 02");
    assert.ok(
      await p.getByRole("menuitem", { name: "Entfernen" }).isDisabled(),
    );
  });
  flow("Auftrag", "Aufträge", async ({ p, click, menu, said }) => {
    await click("Auftrag erstellen");
    const next = p.locator("dialog").getByText("Weiter", { exact: true });
    assert.ok(await next.isDisabled());
    await p.getByLabel("Name des Auftrags").fill("Testauftrag");
    await p.getByLabel("Systeme suchen").fill("PVE-CL01");
    await click("Alle Treffer auswählen");
    await next.click();
    await p.locator("dialog").getByText("Archiv").click();
    await next.click();
    await p.getByLabel("Start").selectOption("weekly");
    await click("Sa");
    await p.getByLabel("Uhrzeit").fill("23:15");
    await next.click();
    await p.locator("dialog").getByText("GFS-Prinzip").click();
    await p.getByLabel("Jährliche").fill("5");
    await next.click();
    await p.getByLabel("Skript vor dem Backup").fill("/opt/vorher.sh");
    await next.click();
    for (const text of [
      "PVE-CL01-01, PVE-CL01-02, PVE-CL01-03",
      "Mo, Di, Mi, Do, Fr, Sa, 23:15 Uhr",
      "7 tägliche, 4 wöchentliche, 12 monatliche, 5 jährliche",
    ])
      await p.locator("dialog dd", { hasText: text }).waitFor();
    await click("Auftrag anlegen");
    await said("Auftrag gespeichert");
    // Folgeauftrag: startet nur nach Erfolg
    await menu("Testauftrag", "Bearbeiten");
    await next.click();
    await next.click();
    await p.getByLabel("Start").selectOption("after");
    assert.ok(
      await p.getByLabel("Nur nach erfolgreichem Abschluss").isChecked(),
    );
    for (let i = 0; i < 3; i++) await next.click();
    await click("Änderungen speichern");
    await p.getByText("Nach Nacht-Backup").waitFor();
    await menu("Testauftrag", "Jetzt starten");
    await click("Jetzt starten");
    await said("Testauftrag gestartet");
    await menu("Testauftrag", "Zeitplan anhalten");
    await said("Zeitplan angehalten");
    await menu("Testauftrag", "Löschen");
    await click("Löschen");
    await said("Auftrag gelöscht");
    await p.getByRole("tab", { name: "Zeitplan" }).click();
    assert.equal(await p.locator(".calendar section").count(), 7);
    assert.equal(
      await p.locator(".calendar button", { hasText: "Nacht-Backup" }).count(),
      7,
    );
    await click("Nächste Woche");
    await click("Heute");
  });
  flow("Verlauf und Nachweis", "Aktivitäten/Verlauf", async ({ p, click }) => {
    await p.getByLabel("Status").selectOption("failed");
    await p.locator("tbody .state.ok").first().waitFor({ state: "detached" });
    await p.locator("tbody .state.bad").first().waitFor();
    const wait = p.waitForEvent("download");
    await click("CSV exportieren");
    const file = await readFile(await (await wait).path(), "utf8");
    assert.match(file, /^\ufeff"System";"Auftrag";"Status"/);
    assert.ok(!file.includes('"success"') && file.includes('"failed"'));
    // Protokoll einer Wiederherstellung mit Quelle, Ziel und Hardware
    await p.getByLabel("Status").selectOption("");
    await p
      .getByLabel("Art", { exact: true })
      .selectOption({ label: "Wiederherstellungen" });
    await p.getByText("SRV-004 → SRV-004 · Dell Inc. PowerEdge R750").waitFor();
    const report = p.waitForEvent("download");
    await click("CSV exportieren");
    const text = await readFile(await (await report).path(), "utf8");
    assert.match(
      text,
      /"SRV-004";.*"SRV-004 · Datenträger 0";"Dell Inc. PowerEdge R750";"DEMO-0002";"Dell Inc. PowerEdge R750";"DEMO-0001";"C:";"2/,
    );
    await click("SRV-004");
    for (const text of [
      "DEMO-0001",
      "DEMO-0002",
      "Datenträger 0",
      "Erster Start",
    ])
      await p.locator("dialog").getByText(text, { exact: true }).waitFor();
  });
  flow("Dateien", "Backups", async ({ p, click, said }) => {
    await click("Wiederherstellen");
    const next = p.locator("dialog").getByText("Weiter", { exact: true });
    // Ein VMware-Host hat keine eigenen Backups, seine VMs schon
    const names = await p
      .locator("dialog select")
      .first()
      .locator("option")
      .allTextContents();
    assert.ok(
      names.includes("PVE-CL01-01") && !names.some((x) => /^VC-CL/.test(x)),
    );
    await p.locator("dialog select").first().selectOption({
      label: "SRV-005",
    });
    await p.locator("dialog [type=radio]").nth(1).check();
    await next.click();
    await next.click();
    await click("Daten");
    await p.getByLabel("Projekte", { exact: true }).check();
    await p.getByText("Ursprünglicher Ort").waitFor();
    // Gäste ohne eigenen Agent brauchen ein anderes Ziel
    await p.getByText("Anderes Ziel").click();
    assert.ok(await next.isDisabled());
    await p.getByLabel("Zielsystem").selectOption({ label: "SRV-008" });
    await p.getByLabel("Zielordner").fill("/srv/zurueck");
    await p
      .getByLabel("Wenn eine Datei schon vorhanden ist")
      .selectOption("always");
    await next.click();
    // Überschreiben erst nach ausdrücklicher Bestätigung mit Systemname
    const start = p
      .locator("dialog")
      .getByText("Wiederherstellung starten", { exact: true });
    assert.ok(await start.isDisabled());
    await p.getByLabel("Vorhandene Dateien auf SRV-008 überschreiben").check();
    await start.click();
    await said("Wiederherstellung gestartet");
  });
  flow("System und VM", "Backups", async ({ p, click, said }) => {
    const next = p.locator("dialog").getByText("Weiter", { exact: true });
    await click("Wiederherstellen");
    await next.click();
    await p.locator("dialog").getByText("Ganzes System").click();
    await next.click();
    await next.click();
    await click("Wiederherstellung starten");
    await p.locator("output", { hasText: "DEMO-CODE" }).waitFor();
    await click("Fertig");
    await click("Wiederherstellen");
    await next.click();
    await p.locator("dialog").getByText("Als neue virtuelle Maschine").click();
    await next.click();
    await p.getByLabel("Zielhost").selectOption({ label: "PVE-CL01-02" });
    await p.getByLabel("Speicher auf dem Host").waitFor();
    await p.getByText("Original ersetzen").click();
    await next.click();
    assert.ok(
      await p
        .locator("dialog")
        .getByText("Wiederherstellung starten", { exact: true })
        .isDisabled(),
    );
    await p.locator("dialog [type=checkbox]").check();
    await click("Wiederherstellung starten");
    await said("Wiederherstellung gestartet");
  });
  flow(
    "Löschen mit zweiter Freigabe",
    "Backups",
    async ({ p, click, said }) => {
      await p
        .getByRole("button", { name: /^Aktionen/ })
        .first()
        .click();
      await p.getByRole("menuitem", { name: "Löschung beantragen" }).click();
      await click("Löschung beantragen");
      await said("Ein zweiter Administrator muss zustimmen");
      await p.evaluate(() => (location.hash = "Verwaltung/Freigaben"));
      // Eigene Anträge kann niemand selbst freigeben
      await p.getByText("Wartet auf zweite Person").waitFor();
      assert.equal(
        await p.getByRole("button", { name: "Genehmigen" }).count(),
        1,
      );
      await click("Genehmigen");
      await click("Genehmigen und löschen");
      await said("Backup gelöscht");
      await p.getByRole("button", { name: "Genehmigen" }).waitFor({
        state: "detached",
      });
      // Der freigegebene Stand vom ersten Antrag ist fort
      await click("Backups");
      const pages = await p.getByText(/^Seite 1 von/).innerText();
      assert.equal(pages, "Seite 1 von 50");
      await p.getByLabel("Seitengröße").selectOption("100");
      for (let i = 0; i < 12; i++) await click("Weiter");
      assert.equal(await p.locator("tbody tr").count(), 47);
    },
  );
  flow("Verwaltung", "Verwaltung", async ({ p, click, menu, said }) => {
    const tab = (name) => p.getByRole("tab", { name: titled(name) }).click();
    await p.getByLabel("Gleichzeitige Backups").fill("4");
    await click("Speichern");
    await said("Einstellungen gespeichert");
    await tab("Benutzer");
    await click("Benutzer anlegen");
    await p.getByLabel("Name").fill("pruefer");
    await p.getByLabel("Passwort").fill("nur-ein-Test-1");
    await p.getByLabel("Rolle").selectOption("restore");
    await click("Anlegen");
    await p.getByRole("cell", { name: "pruefer", exact: true }).waitFor();
    await menu("pruefer", "Rolle ändern");
    await p.locator("dialog select").selectOption("admin");
    await click("Ändern");
    await said("Rolle geändert");
    await p
      .getByRole("row", { name: /pruefer/ })
      .getByText("Administrator", { exact: true })
      .waitFor();
    await menu("pruefer", "Entfernen");
    await click("Entfernen");
    await said("Benutzer entfernt");
    await click("Aktionen Admin");
    assert.ok(
      await p.getByRole("menuitem", { name: "Entfernen" }).isDisabled(),
    );
    await p.keyboard.press("Escape");
    await tab("Protokolle");
    await p.getByLabel("Kategorie").selectOption("Benutzer");
    await p.getByRole("cell", { name: "Benutzer entfernt" }).waitFor();
    await p.getByLabel("Kategorie").selectOption("");
    await p.getByLabel("Nur Fehler").check();
    await p.locator("tbody .state.ok").first().waitFor({ state: "detached" });
    await p.locator("tbody .state.bad").first().waitFor();
    await tab("Netzwerk");
    await p.getByLabel("Gateway").fill("192.0.2.254");
    await click("Netzwerk ändern");
    await p.locator("dialog").waitFor();
    await click("Netzwerk ändern");
    await said("Einstellungen gespeichert");
    await tab("Zertifikate");
    await p.getByText(/läuft in \d+ Tagen ab/).waitFor();
    await tab("Updates und Wartung");
    await click("Jetzt bereinigen");
    await said("Bereinigung gestartet");
  });
});
