import { deletedVms, normalizeInventory } from "./inventory";
import { useEffect, useRef, useState } from "react";
import { demo } from "./demo";
import {
  isActive,
  withRestores,
  type Data,
  type Extra,
  type Job,
} from "./model";
export const server = import.meta.env.VITE_DATA_MODE === "server";
export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}
// Der Browser meldet Verbindungsfehler auf Englisch
const reach = (url: string, options: RequestInit) =>
  fetch(url, options).catch((e) => {
    throw Error(
      e?.name === "TimeoutError"
        ? "Der Server antwortet nicht."
        : "Keine Verbindung zum Server.",
    );
  });
type Method = "GET" | "POST" | "PUT" | "PATCH" | "DELETE";
export async function request<T>(
  path: string,
  method: Method = "GET",
  body?: unknown,
  wait = 30000,
): Promise<T> {
  const used: Record<string, string> = active
    ? { "X-Bastion-Active": "1" }
    : {};
  active = false;
  const res = await reach("/api/" + path, {
    method,
    credentials: "same-origin",
    cache: "no-store",
    signal: AbortSignal.timeout(wait),
    ...(method === "GET"
      ? { headers: used }
      : {
          headers: { "X-Bastion": "1", "Content-Type": "application/json" },
          body: JSON.stringify(body ?? {}),
        }),
  });
  if (!res.ok) {
    const plain = !res.headers.get("content-type")?.includes("html");
    const text = plain ? (await res.text()).trim().slice(0, 400) : "";
    throw new ApiError(
      res.status,
      text
        ? text[0].toUpperCase() + text.slice(1)
        : res.status === 403
          ? "Zugriff verweigert"
          : "API-Fehler " + res.status,
    );
  }
  if (!res.headers.get("content-type")?.includes("json"))
    throw Error("Keine JSON-Antwort. API-Verbindung prüfen.");
  return res.json();
}
// Datei als Inhalt der Anfrage. fetch kennt keinen Fortschritt beim Senden
export const upload = (
  path: string,
  file: Blob | undefined,
  password: string,
  progress?: (percent: number) => void,
) =>
  new Promise<void>((done, fail) => {
    const x = new XMLHttpRequest();
    x.open("POST", "/api/" + path);
    x.setRequestHeader("X-Bastion", "1");
    x.setRequestHeader("X-Bastion-Active", "1");
    // Kopfzeilen fassen keine Umlaute
    x.setRequestHeader(
      "X-Bastion-Passphrase",
      btoa(String.fromCharCode(...new TextEncoder().encode(password))),
    );
    if (progress)
      x.upload.onprogress = (e) =>
        progress(Math.floor((e.loaded / e.total) * 100));
    x.onload = () => {
      if (x.status < 300) return done();
      const html = x.getResponseHeader("content-type")?.includes("html");
      fail(
        new ApiError(
          x.status,
          (!html && x.responseText.trim()) || "API-Fehler " + x.status,
        ),
      );
    };
    x.onerror = () => fail(Error("Übertragung abgebrochen."));
    x.send(file);
  });
export const login = (name: string, password: string) =>
  request("login", "POST", { name, password });
export const logout = () => request("logout", "POST");
// Wer was darf, wie im Server (rights in auth.go)
const rights = {
  files: ["restore", "operator", "admin", "super"],
  operator: ["operator", "admin", "super"],
  restore: ["restore", "admin", "super"],
  admin: ["admin", "super"],
  super: ["super"],
};
export type Right = keyof typeof rights;
export const allowed = (role: string, right: Right) =>
  rights[right].includes(role);

// Der Server beendet Sitzungen ohne Eingabe. Die laufenden Abfragen dieser
// Seite zählen nur, wenn seit der letzten jemand Maus oder Tastatur benutzt hat
let active = true;
for (const type of ["pointermove", "pointerdown", "keydown", "wheel"])
  addEventListener(type, () => (active = true), {
    capture: true,
    passive: true,
  });

// Was eine Seite zusätzlich zu den gemeinsamen Daten braucht
async function extras(page: string, role: string): Promise<Extra> {
  const admin = allowed(role, "admin");
  const waiting = () =>
    admin ? request<Extra["requests"]>("deletion-requests") : undefined;
  const looks = () =>
    admin ? request<Extra["notices"]>("identity-notices") : undefined;
  const stats = () =>
    request<{ days: Extra["days"]; zone?: string }>("stats?days=30");
  if (page === "Übersicht") {
    const [{ days }, requests, notices, certificate] = await Promise.all([
      stats(),
      waiting(),
      looks(),
      // Für die Meldung zum Ablauf. Ihr Fehlen darf die Startseite nicht sperren
      admin
        ? request<Extra["certificate"]>("settings/web-certificate").catch(
            (e) => {
              if (e instanceof ApiError && e.status === 401) throw e;
              return undefined;
            },
          )
        : undefined,
    ]);
    return { days, requests, notices, certificate };
  }
  if (page === "Systeme") {
    const [history, notices] = await Promise.all([
      request<Job[]>("jobs?limit=300"),
      looks(),
    ]);
    return { history, notices };
  }
  if (page === "Aktivitäten") {
    // Kleine Sicherungen melden ihre Größe nur im Sicherungsstand
    const [history, snapshots, restores] = await Promise.all([
      request<Job[]>("jobs?limit=1000"),
      request<Extra["snapshots"]>("snapshots"),
      request<Extra["restores"]>("restores"),
    ]);
    return { history: withRestores(history, restores), snapshots, restores };
  }
  if (page === "Aufträge") return { zone: (await stats()).zone };
  if (page === "Backups")
    return { snapshots: await request<Extra["snapshots"]>("snapshots") };
  if (page === "Verwaltung" && admin) {
    const [
      requests,
      notices,
      users,
      audit,
      settings,
      certificate,
      backup,
      rescue,
      history,
    ] = await Promise.all([
      waiting(),
      looks(),
      request<Extra["users"]>("users"),
      request<Extra["audit"]>("audit"),
      request<Extra["settings"]>("settings"),
      request<Extra["certificate"]>("settings/web-certificate"),
      request<Extra["backup"]>("server-backup"),
      request<Extra["rescue"]>("rescue-status"),
      request<Job[]>("jobs?status=failed&limit=300"),
    ]);
    return {
      requests,
      notices,
      users,
      audit,
      settings,
      certificate,
      backup,
      rescue,
      history,
    };
  }
  return {};
}
export function useBastion(page: string) {
  const [data, set] = useState<Data | null>(() => (server ? null : demo()));
  const [error, fail] = useState(""),
    [signedOut, signin] = useState(false),
    [revision, reload] = useState(0);
  const full = useRef<() => Promise<void>>(async () => {});
  useEffect(() => {
    if (!server || signedOut) return;
    let closed = false,
      busy = false,
      again = false,
      next = 0,
      soon: ReturnType<typeof setTimeout> | undefined,
      stream: EventSource | undefined;
    const refresh = async (all = false) => {
      if (closed) return;
      if (busy) {
        again ||= all;
        return;
      }
      busy = true;
      try {
        const whole = all || next % 6 === 0;
        // Die Übersicht zeigt den Zustand der Nodes, er soll aktuell sein
        const fresh = whole || page === "Übersicht";
        const user = whole ? await request<Data["user"]>("me") : undefined;
        if (closed) return;
        const [summary, jobs, metrics, agents, stores, plans, more, latest] =
          await Promise.all([
            request<Data["summary"]>("dashboard"),
            request<Job[]>("jobs?status=active&limit=1000"),
            // Ältere Server kennen die Messwerte noch nicht
            page === "Übersicht"
              ? request<{ samples: Data["metrics"] }>("server/metrics").catch(
                  (e) => {
                    if (e instanceof ApiError && e.status === 401) throw e;
                    return { samples: [] };
                  },
                )
              : undefined,
            fresh ? request<Data["agents"]>("agents") : undefined,
            whole ? request<Data["stores"]>("storages") : undefined,
            whole ? request<Data["plans"]>("plans") : undefined,
            whole ? extras(page, user!.role) : undefined,
            whole ? request<Job[]>("jobs?limit=1") : undefined,
          ]);
        if (closed) return;
        if (typeof summary?.snapshots !== "number" || (whole && !user?.name))
          throw Error("Unerwartetes API-Format");
        const reported = summary.last_backup_finished;
        const last =
          reported !== undefined
            ? (reported ?? 0)
            : whole
              ? Math.max(
                  0,
                  ...(
                    (await request<Job[]>(
                      "jobs?type=backup&status=success&limit=1000",
                    )) ?? []
                  ).map((j) => j.finished),
                )
              : undefined;
        if (closed) return;
        set((old) => ({
          ...old,
          ...more,
          user: user ?? old!.user,
          summary,
          jobs: jobs ?? [],
          latest: whole ? latest?.[0] : old!.latest,
          metrics: metrics ? (metrics.samples ?? []) : (old?.metrics ?? []),
          last: last ?? old?.last ?? 0,
          agents: fresh ? normalizeInventory(agents ?? []) : old!.agents,
          deleted: fresh ? deletedVms(agents ?? []) : old!.deleted,
          stores: whole ? (stores ?? []) : old!.stores,
          plans: whole ? (plans ?? []) : old!.plans,
        }));
        fail("");
        next++;
        if (!stream) {
          stream = new EventSource("/api/events");
          stream.onmessage = (e) => {
            try {
              const { type, data: j } = JSON.parse(e.data);
              if (type === "enrolled") void refresh(true);
              if (type === "agent" && j?.id)
                set((old) =>
                  old
                    ? {
                        ...old,
                        agents: old.agents.map((a) =>
                          a.id === j.id
                            ? {
                                ...a,
                                online: !!j.online,
                                away: a.laptop && !j.online,
                              }
                            : a,
                        ),
                      }
                    : null,
                );
              if (type !== "job" || !j?.id) return;
              // Danach gibt es neue Sicherungen und Belegungen. Enden viele
              // Vorgänge auf einmal, genügt ein gemeinsamer Abruf
              if (!isActive(j))
                soon ??= setTimeout(() => {
                  soon = undefined;
                  void refresh(true);
                }, 2000);
              set((old) => {
                if (!old) return null;
                const without = (list?: Job[]) =>
                  list?.filter((a) => a.id !== j.id);
                const jobs = without(old.jobs)!;
                // Dieselbe Reihenfolge wie beim Abruf, sonst springen die Zeilen
                return isActive(j)
                  ? { ...old, jobs: [j, ...jobs].sort((a, b) => b.id - a.id) }
                  : {
                      ...old,
                      jobs,
                      latest: j.id >= (old.latest?.id ?? 0) ? j : old.latest,
                      history: old.history && [j, ...without(old.history)!],
                    };
              });
            } catch {
              void refresh();
            }
          };
          stream.onopen = () => {
            if (next > 1) void refresh();
          };
        }
      } catch (e) {
        if (closed) return;
        if (e instanceof ApiError && e.status === 401) {
          set(null);
          signin(true);
        } else
          fail(e instanceof Error ? e.message : "Verbindung fehlgeschlagen");
      } finally {
        busy = false;
        if (again) {
          again = false;
          void refresh(true);
        }
      }
    };
    full.current = () => refresh(true);
    void refresh();
    const timer = setInterval(refresh, 10000);
    return () => {
      closed = true;
      clearInterval(timer);
      clearTimeout(soon);
      stream?.close();
    };
  }, [revision, signedOut, page]);
  return {
    data,
    set,
    error,
    signedOut,
    refresh: () => full.current(),
    retry: () => {
      fail("");
      signin(false);
      reload((n) => n + 1);
    },
    exit: async () => {
      await logout();
      signin(true);
      set(null);
    },
  };
}
