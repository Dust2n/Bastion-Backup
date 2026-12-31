import {
  createContext,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import {
  Ban,
  CircleCheck,
  CirclePause,
  CirclePlay,
  CircleX,
  Clock,
  Ellipsis,
  Info,
  TriangleAlert,
  X,
  type LucideIcon,
  ChevronUp,
} from "lucide-react";
import { useApp, useGuard, useRun } from "./app";

// Mit Warnschwelle zeigt der Balken eine Belegung, ohne einen Fortschritt
export function Bar({ value, warn }: { value: number; warn?: number }) {
  const v = Math.min(100, Math.max(0, value));
  return (
    <div
      className={"bar" + (warn ? (v >= warn ? " level full" : " level") : "")}
    >
      <div style={{ width: v + "%" }} />
    </div>
  );
}
const states: Record<string, [string, string, LucideIcon]> = {
  running: ["Läuft", "run", CirclePlay],
  waiting: ["Wartet", "off", Clock],
  queued: ["Eingereiht", "off", Clock],
  paused: ["Pausiert", "pause", CirclePause],
  success: ["Erfolgreich", "ok", CircleCheck],
  failed: ["Fehlgeschlagen", "bad", CircleX],
  canceled: ["Abgebrochen", "off", Ban],
};
export function Status({ s }: { s: string }) {
  const [text, tone, Icon] = states[s] ?? [s, "off", Info];
  return (
    <span className={"state " + tone}>
      <Icon /> {text}
    </span>
  );
}
export type Tone = "ok" | "bad" | "warn" | "off";
export function State({ tone, children }: { tone: Tone; children: ReactNode }) {
  const Icon = { ok: CircleCheck, bad: CircleX, warn: TriangleAlert, off: Ban }[
    tone
  ];
  return (
    <span className={"state " + tone}>
      <Icon /> {children}
    </span>
  );
}
export const Online = ({ on }: { on: boolean }) => (
  <State tone={on ? "ok" : "off"}>{on ? "Online" : "Offline"}</State>
);
export const Two = ({ a, b }: { a: ReactNode; b: ReactNode }) => (
  <div className="two">
    {a}
    <small>{b}</small>
  </div>
);
export function Note({
  tone = "info",
  onClose,
  children,
}: {
  tone?: "info" | "warn" | "bad";
  onClose?: () => void;
  children: ReactNode;
}) {
  const Icon = tone === "info" ? Info : TriangleAlert;
  return (
    <div className={"note " + tone}>
      <Icon />
      <div>{children}</div>
      {onClose && (
        <button type="button" aria-label="Hinweis schließen" onClick={onClose}>
          <X />
        </button>
      )}
    </div>
  );
}
export const Missing = ({ children }: { children: ReactNode }) => (
  <Note>
    <b>Im Server noch nicht verfügbar</b>
    <br />
    {children}
  </Note>
);
export function Tabs({
  tabs,
  tab,
  go,
}: {
  tabs: string[];
  tab: string;
  go: (tab: string) => void;
}) {
  return (
    <div className="tabs" role="tablist">
      {tabs.map((t) => (
        <button
          key={t}
          role="tab"
          aria-selected={t === tab}
          onClick={() => go(t)}
        >
          {t}
        </button>
      ))}
    </div>
  );
}
// Aktionen der Seite stehen in der Symbolleiste neben dem Titel
export function Actions({ children }: { children: ReactNode }) {
  const { slot } = useApp();
  return slot && createPortal(children, slot);
}
/** Sortierte Spalte. `sign` ist 1 für aufsteigend und -1 für absteigend. */
export type Sort = {
  head: string;
  sign: number;
  heads: Record<string, number>;
  by: (head: string) => void;
};
/** `heads` nennt je Spalte die Richtung des ersten Klicks. */
export function useSort(first: string, heads: Record<string, number>): Sort {
  const { filters, filter } = useApp();
  const wish = filters.sortierung ?? "";
  const name = wish.replace(/^-/, "");
  const known = Object.hasOwn(heads, name);
  const head = known ? name : first;
  const sign = known ? (wish === name ? 1 : -1) : heads[first];
  return {
    head,
    sign,
    heads,
    by: (h) => {
      const next = h === head ? -sign : heads[h];
      filter({
        sortierung:
          h === first && next === heads[first]
            ? undefined
            : (next < 0 ? "-" : "") + h,
      });
    },
  };
}
/** Ausschnitt einer Liste, die der Server durchsucht. */
export type Range = { q: string; offset: number; limit: number };
export type Found<T> = { total: number; entries: T[] };
// Tabelle mit Suche und Seitenwahl. find liefert die Treffer zur Suche, load
// holt sie seitenweise, bei jeder Änderung in watch erneut.
export function List<T>({
  heads,
  find,
  load,
  watch = [],
  row,
  tools,
  empty = "Keine Einträge vorhanden.",
  onReset,
  sort,
}: {
  heads: ReactNode[] | ((page: T[]) => ReactNode[]);
  find?: (q: string) => T[];
  load?: (range: Range) => Promise<Found<T>>;
  watch?: unknown[];
  row: (item: T, index: number, page: T[]) => ReactNode;
  tools?: ReactNode | ((total: number) => ReactNode);
  empty?: string;
  onReset?: () => void;
  sort?: Sort;
}) {
  const { filters, filter } = useApp();
  const q = filters.suche ?? "";
  // Mit anderen Filtern oder anderer Sortierung beginnt die Liste von vorn
  const view = JSON.stringify(filters);
  const [at, turn] = useState({ index: 0, view }),
    [limit, count] = useState(25);
  const index = at.view === view ? at.index : 0;
  const move = (index: number) => turn({ index, view });
  const [found, receive] = useState<Found<T>>(),
    [error, fail] = useState("");
  const list = find?.(q.trim().toLowerCase());
  const total = list?.length ?? found?.total ?? 0;
  // Kurze Listen brauchen keine Suche. Einmal gezeigt bleibt sie stehen
  const searchable = useRef(false);
  searchable.current ||= total > 10 || !!q;
  const last = Math.max(0, Math.ceil(total / limit) - 1);
  const current = Math.min(index, last);
  const typed = useRef(q);
  useEffect(() => {
    if (!load) return;
    let closed = false;
    // Beim Tippen erst fragen, wenn eine Pause entsteht
    const wait = setTimeout(
      () => {
        typed.current = q;
        load({ q: q.trim(), offset: current * limit, limit }).then(
          (f) => {
            if (closed) return;
            receive(f);
            fail("");
          },
          (e: Error) => !closed && fail(e.message),
        );
      },
      q === typed.current ? 0 : 250,
    );
    return () => {
      closed = true;
      clearTimeout(wait);
    };
  }, [view, current, limit, ...watch]);
  const page =
    list?.slice(current * limit, (current + 1) * limit) ?? found?.entries ?? [];
  return (
    <div className="card">
      {error && <Note tone="bad">{error}</Note>}
      {(searchable.current || tools) && (
        <div className="tools">
          {searchable.current && (
            <input
              type="search"
              placeholder="Filtern …"
              aria-label="Liste filtern"
              value={q}
              onChange={(e) => {
                filter({ suche: e.target.value });
                onReset?.();
              }}
            />
          )}
          {typeof tools === "function" ? tools(total) : tools}
        </div>
      )}
      <div className="scroll">
        <table>
          <thead>
            <tr>
              {(typeof heads === "function" ? heads(page) : heads).map(
                (h, i) =>
                  sort && typeof h === "string" && h in sort.heads ? (
                    <th
                      key={i}
                      aria-sort={
                        h !== sort.head
                          ? undefined
                          : sort.sign > 0
                            ? "ascending"
                            : "descending"
                      }
                    >
                      <button type="button" onClick={() => sort.by(h)}>
                        {h}
                        <ChevronUp />
                      </button>
                    </th>
                  ) : (
                    <th key={i}>
                      {h === "Aktionen" ? (
                        <span className="hidden">{h}</span>
                      ) : (
                        h
                      )}
                    </th>
                  ),
              )}
            </tr>
          </thead>
          <tbody>{page.map(row)}</tbody>
        </table>
        {!total && (list || found) && <p>{q ? "Keine Treffer." : empty}</p>}
        {!list && !found && !error && <p>Wird geladen …</p>}
      </div>
      {total > 25 && (
        <div className="tools">
          <select
            aria-label="Seitengröße"
            value={limit}
            onChange={(e) => {
              count(+e.target.value);
              move(0);
              onReset?.();
            }}
          >
            {[25, 50, 100].map((n) => (
              <option key={n} value={n}>
                {n} pro Seite
              </option>
            ))}
          </select>
          <button disabled={!current} onClick={() => move(current - 1)}>
            Zurück
          </button>
          <span>
            Seite {current + 1} von {last + 1}
          </span>
          <button disabled={current >= last} onClick={() => move(current + 1)}>
            Weiter
          </button>
        </div>
      )}
    </div>
  );
}
export type Item = {
  name: string;
  icon?: LucideIcon;
  run: () => void;
  danger?: boolean;
  // Begründung, warum der Eintrag gesperrt ist
  off?: string | false;
};
export function Menu({
  label,
  items,
}: {
  label: string;
  items: (Item | false | undefined)[];
}) {
  const [shown, show] = useState(false);
  const box = useRef<HTMLDivElement>(null),
    button = useRef<HTMLButtonElement>(null);
  const list = items.filter((i): i is Item => !!i);
  useEffect(() => {
    if (!shown) return;
    const el = box.current!,
      r = button.current!.getBoundingClientRect();
    el.showPopover();
    const h = el.offsetHeight;
    el.style.left = Math.max(8, r.right - el.offsetWidth) + "px";
    el.style.top =
      (r.bottom + h + 8 > innerHeight
        ? Math.max(8, r.top - h - 4)
        : r.bottom + 4) + "px";
    el.querySelector<HTMLButtonElement>("button:enabled")?.focus();
    // Ein nachlaufendes Rollen vor dem Klick verschiebt nichts mehr
    const hide = () => {
      if (button.current?.getBoundingClientRect().top !== r.top) show(false);
    };
    addEventListener("resize", hide);
    addEventListener("scroll", hide, true);
    return () => {
      removeEventListener("resize", hide);
      removeEventListener("scroll", hide, true);
    };
  }, [shown]);
  if (!list.length) return null;
  return (
    <>
      <button
        ref={button}
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={shown}
        onClick={() => show(true)}
      >
        <Ellipsis />
      </button>
      {shown && (
        <div
          ref={box}
          popover="auto"
          className="menu"
          role="menu"
          onToggle={(e) => {
            if (e.newState === "closed") show(false);
          }}
          onKeyDown={(e) => {
            const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
            if (!step) return;
            e.preventDefault();
            const all = [
              ...e.currentTarget.querySelectorAll<HTMLButtonElement>(
                "button:enabled",
              ),
            ];
            const at = all.indexOf(document.activeElement as HTMLButtonElement);
            all[(at + step + all.length) % all.length]?.focus();
          }}
        >
          {list.map(({ name, icon: Icon, run, danger, off }) => (
            <button
              key={name}
              role="menuitem"
              className={danger ? "danger" : undefined}
              disabled={!!off}
              title={off || undefined}
              onClick={() => {
                show(false);
                button.current?.focus();
                run();
              }}
            >
              {Icon && <Icon />}
              {name}
            </button>
          ))}
        </div>
      )}
    </>
  );
}
// Eingaben in einem Fenster gelten als gespeichert, auch wenn es offen bleibt
const Saved = createContext(() => {});
export const useSaved = () => useContext(Saved);
type Input = HTMLInputElement;
const content = (e: Input) =>
  ["checkbox", "radio"].includes(e.type) ? String(e.checked) : e.value;
// Fenster: seitlich rechts oder mittig. `changed` meldet Eingaben, die nicht
// mehr in einem sichtbaren Feld stehen
export function Modal({
  title,
  side,
  wide,
  changed,
  className = "",
  children,
}: {
  title: ReactNode;
  side?: boolean;
  wide?: boolean;
  changed?: boolean;
  className?: string;
  children: ReactNode;
}) {
  const { close, ask } = useApp();
  const ref = useRef<HTMLDialogElement>(null),
    id = useId();
  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    ref.current?.showModal();
    // React entfernt das Fenster, ohne es zu schließen. Dann gibt der Browser
    // den Fokus nicht zurück. Fehlt die Zeile inzwischen, geht er zum Titel
    return () => {
      if (before?.isConnected && before !== document.body)
        before.focus({ preventScroll: true });
      else if (document.activeElement === document.body)
        document.querySelector<HTMLElement>("main h1")?.focus();
    };
  }, []);
  // Felder mit dem Wert, den sie vor der ersten Eingabe hatten
  const fields = useRef(new Map<Input, string | undefined>());
  const note = (e: { target: EventTarget }, value?: string) => {
    const el = e.target as Input;
    if (!el.matches("input, select, textarea") || el.type === "search") return;
    if (!fields.current.has(el)) fields.current.set(el, value);
  };
  const edited = () =>
    !!changed ||
    [...fields.current].some(([el, v]) => el.isConnected && content(el) !== v);
  useGuard(edited, "dialog");
  const dismiss = () => (edited() ? ask(close) : close());
  return (
    <dialog
      ref={ref}
      aria-labelledby={id}
      className={(side ? "" : "center ") + (wide ? "wide " : "") + className}
      onCancel={(e) => {
        // Escape in einem Menü darf nicht das ganze Fenster schließen
        if (e.target !== ref.current) return;
        e.preventDefault();
        dismiss();
      }}
      onClose={(e) => {
        // Nach mehrmals Escape schließt der Browser, ohne vorher zu fragen
        if (e.target !== ref.current) return;
        ref.current.showModal();
        dismiss();
      }}
      onFocus={(e) => note(e, content(e.target as unknown as Input))}
      onInput={(e) => note(e)}
      onMouseDown={(e) => {
        // Assistenten nicht versehentlich durch einen Klick daneben schließen
        if (!wide && e.target === ref.current) dismiss();
      }}
    >
      <article>
        <h2 id={id}>
          {title}
          <button type="button" aria-label="Schließen" onClick={dismiss}>
            <X />
          </button>
        </h2>
        <Saved value={() => fields.current.clear()}>{children}</Saved>
      </article>
    </dialog>
  );
}
export function Field({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: ReactNode;
  children: ReactNode;
}) {
  return (
    <label>
      {label}
      {children}
      {hint && <small>{hint}</small>}
    </label>
  );
}
export function Check({
  children,
  ...props
}: { children: ReactNode } & React.InputHTMLAttributes<HTMLInputElement>) {
  return (
    <label className="check">
      <input type="checkbox" {...props} />
      <span>{children}</span>
    </label>
  );
}
export function Choice({
  on,
  title,
  hint,
  off,
  pick,
}: {
  on: boolean;
  title: ReactNode;
  hint?: ReactNode;
  off?: string | false;
  pick: () => void;
}) {
  return (
    <button
      type="button"
      className="choice"
      aria-pressed={on}
      disabled={!!off}
      onClick={pick}
    >
      <b>{title}</b>
      <small>{off || hint}</small>
    </button>
  );
}
export const Steps = ({ names, step }: { names: string[]; step: number }) => (
  <ol className="steps">
    {names.map((n, i) => (
      <li
        key={n}
        aria-current={i === step ? "step" : undefined}
        data-done={i < step}
      >
        <span>{i + 1}</span>
        {n}
      </li>
    ))}
  </ol>
);
// Angaben ohne Wert entfallen
export const Facts = ({
  rows,
}: {
  rows: ([string, ReactNode] | false | undefined | null | "")[];
}) => (
  <dl>
    {rows.map(
      (r) =>
        r &&
        r[1] &&
        r[1] !== "–" && (
          <div key={r[0]}>
            <dt>{r[0]}</dt>
            <dd>{r[1]}</dd>
          </div>
        ),
    )}
  </dl>
);
// Formular im Fenster mit Fehlermeldung und Schaltflächen
export function Form({
  label,
  submit,
  danger,
  off,
  extra,
  back = "Abbrechen",
  children,
}: {
  label: string;
  submit: (fields: Record<string, string>) => Promise<string | void>;
  danger?: boolean;
  off?: boolean;
  extra?: ReactNode;
  back?: string;
  children: ReactNode;
}) {
  const { close } = useApp();
  const { busy, error, run } = useRun();
  return (
    <form
      onSubmit={(e: FormEvent<HTMLFormElement>) => {
        e.preventDefault();
        const fields: Record<string, string> = {};
        for (const [k, v] of new FormData(e.currentTarget))
          fields[k] = /pass/i.test(k) ? String(v) : String(v).trim();
        void run(() => submit(fields), close);
      }}
    >
      {children}
      {error && <Note tone="bad">{error}</Note>}
      <div className="actions">
        {extra}
        <button type="button" onClick={close}>
          {back}
        </button>
        <button
          className={danger ? "primary danger" : "primary"}
          disabled={busy || off}
        >
          {busy ? "Bitte warten" : label}
        </button>
      </div>
    </form>
  );
}
export function Confirm({
  title,
  text,
  label,
  danger,
  back,
  run,
}: {
  title: string;
  text: string;
  label: string;
  danger?: boolean;
  back?: string;
  run: () => Promise<string | void>;
}) {
  return (
    <Modal title={title}>
      <Form label={label} danger={danger} back={back} submit={run}>
        <p>{text}</p>
      </Form>
    </Modal>
  );
}
