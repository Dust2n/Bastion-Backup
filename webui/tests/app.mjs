import { preview } from "vite";
import { chromium } from "playwright-core";

// Stellt die gebauten Dateien lokal bereit. Geprüft wird damit genau das, was
// ausgeliefert wird. `npm test` baut beide Fassungen vorher neu.
export async function start(outDir, port) {
  const site = await preview({
    build: { outDir },
    preview: { host: "127.0.0.1", port },
  });
  const browser = await chromium.launch({
    executablePath: process.env.CHROME ?? "/usr/bin/google-chrome",
    chromiumSandbox: true,
  });
  return {
    browser,
    origin: site.resolvedUrls.local[0],
    async stop() {
      await browser.close();
      await site.close();
    },
  };
}

// Beschriftung ohne das „ …“, das ein Fenster ankündigt
export const titled = (name) =>
  new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}( …)?$`);
