import { createContext, useContext, useEffect, useRef, useState } from "react";
import type { Actions } from "./actions";
import type { Right } from "./api";
import type {
  Agent,
  Data,
  Job,
  PlanRow,
  Snapshot,
  User,
  Volume,
} from "./model";

export type Dialog =
  | { name: "add" }
  | { name: "system"; agent: Agent }
  // Den Vorgang selbst nur, wenn ihn der Server nicht mehr einzeln kennt
  | { name: "job"; id: number; job?: Job }
  | { name: "backup"; agents?: Agent[] }
  | { name: "restore"; agent?: Agent; snapshot?: Snapshot }
  | { name: "planinfo"; id: number }
  | { name: "snapshot"; snapshot: Snapshot }
  | { name: "note"; snapshot: Snapshot }
  | { name: "export"; snapshot: Snapshot }
  | { name: "import" }
  | { name: "volume"; id: number }
  | { name: "plan"; row?: PlanRow; agents?: Agent[] }
  | { name: "assign"; agents: Agent[] }
  | { name: "edit"; agent: Agent }
  | { name: "connection"; agent: Pick<Agent, "id" | "hostname"> }
  | { name: "remove"; agent: Agent }
  | { name: "store"; store?: Volume }
  | { name: "replace"; store: Volume }
  | { name: "move"; store: Volume }
  | { name: "limit"; job: Job }
  | { name: "user"; user?: User }
  | { name: "directory" }
  | { name: "protection" }
  | { name: "password" }
  | { name: "profile" }
  | {
      name: "confirm";
      title: string;
      text: string;
      label: string;
      danger?: boolean;
      // Aufschrift statt „Abbrechen“
      back?: string;
      run: () => Promise<string>;
    };
export type Filters = Record<string, string | undefined>;
export type App = {
  // Platz für die Aktionen der Seite in der Symbolleiste
  slot: HTMLElement | null;
  d: Data;
  act: Actions;
  // Rechte nach Rolle, der Server prüft sie zusätzlich
  can: (right: Right) => boolean;
  open: (dialog: Dialog) => void;
  close: () => void;
  // Fragt nach, ob Eingaben verworfen werden sollen
  ask: (leave: () => void) => void;
  // keep: Filter der Seite behalten, wie sie zuletzt dort eingestellt waren
  go: (page: string, tab?: string, keep?: boolean) => void;
  // Suche, Auswahl und Sortierung der Liste stehen in der Adresse
  filters: Filters;
  filter: (changes: Filters) => void;
  notify: (text: string) => void;
};
export const AppContext = createContext<App>(null!);
export const useApp = () => useContext(AppContext);

// Eingaben, die beim Verlassen der Seite verloren gingen
const guards = new Map<() => boolean, "page" | "dialog">();
export const unsaved = (where?: "page") =>
  [...guards].some(([g, at]) => (!where || at === where) && g());
export function useGuard(changed: () => boolean, at: "page" | "dialog") {
  const latest = useRef(changed);
  latest.current = changed;
  useEffect(() => {
    const guard = () => latest.current();
    guards.set(guard, at);
    return () => void guards.delete(guard);
  }, []);
}

// Führt eine Aktion aus, zeigt den Fortschritt an und fängt Fehler ab
export function useRun() {
  const { notify } = useApp();
  const [busy, wait] = useState(false),
    [error, fail] = useState("");
  async function run(action: () => Promise<string | void>, done?: () => void) {
    if (busy) return;
    wait(true);
    fail("");
    try {
      const text = await action();
      done?.();
      if (text) notify(text);
    } catch (e) {
      fail(e instanceof Error ? e.message : String(e));
    } finally {
      wait(false);
    }
  }
  return { busy, error, run, fail };
}
// Für Menüeinträge ohne Fenster: Fehler erscheinen als Meldung
export function useQuick() {
  const { notify } = useApp();
  const { run, error } = useRun();
  useEffect(() => {
    if (error) notify(error);
  }, [error]);
  return run;
}
