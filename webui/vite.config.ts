import { defineConfig } from "vite";

// Für `npm run dev:server`: leitet API-Aufrufe an einen laufenden
// Bastion-Server weiter. Die Zertifikatsprüfung entfällt nur auf diesem Rechner.
const target = process.env.BASTION_URL ?? "https://127.0.0.1:8443";
const local = /^https:\/\/(127\.0\.0\.1|localhost|\[::1\])(:|\/|$)/.test(
  target,
);

export default defineConfig({
  server: {
    proxy:
      process.env.VITE_DATA_MODE === "server"
        ? { "/api": { target, changeOrigin: true, secure: !local } }
        : undefined,
  },
});
