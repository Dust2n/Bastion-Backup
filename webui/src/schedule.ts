// Zeitpläne liegen im Server als Cron-Ausdruck (Minute Stunde Tag Monat Wochentag).
export type Mode =
  | "manual"
  | "once"
  | "hourly"
  | "daily"
  | "weekly"
  | "monthly"
  | "after"
  | "cron";
export type Schedule = {
  mode: Mode;
  time: string;
  days: number[];
  day: number;
  cron: string;
};
export const weekdays = ["So", "Mo", "Di", "Mi", "Do", "Fr", "Sa"];
const two = (n: number | string) => String(n).padStart(2, "0");
const aliases: Record<string, string> = {
  "@hourly": "0 * * * *",
  "@daily": "0 0 * * *",
  "@midnight": "0 0 * * *",
  "@weekly": "0 0 * * 0",
  "@monthly": "0 0 1 * *",
};
export function parse(expr: string): Schedule {
  const base: Schedule = {
    mode: "manual",
    time: "22:00",
    days: [1, 2, 3, 4, 5],
    day: 1,
    cron: expr,
  };
  if (!expr.trim()) return base;
  const text = aliases[expr.trim()] ?? expr.trim();
  let m = /^(\d+) \* \* \* \*$/.exec(text);
  if (m) return { ...base, mode: "hourly", time: "00:" + two(m[1]) };
  m = /^(\d+) (\d+) (\S+) \* (\S+)$/.exec(text);
  if (m) {
    const time = two(m[2]) + ":" + two(m[1]);
    if (m[3] === "*" && m[4] === "*") return { ...base, mode: "daily", time };
    if (m[4] === "*" && /^\d+$/.test(m[3]))
      return { ...base, mode: "monthly", time, day: +m[3] };
    const days = field(m[4], 0, 7);
    if (m[3] === "*" && days)
      return {
        ...base,
        mode: "weekly",
        time,
        days: [...new Set([...days].map((d) => d % 7))],
      };
  }
  return { ...base, mode: "cron" };
}
export function build(s: Schedule): string {
  const [h, m] = s.time.split(":").map(Number);
  switch (s.mode) {
    case "hourly":
      return m + " * * * *";
    case "daily":
      return m + " " + h + " * * *";
    case "weekly":
      return m + " " + h + " * * " + [...s.days].sort().join(",");
    case "monthly":
      return m + " " + h + " " + s.day + " * *";
    case "cron":
      return s.cron.trim();
    default:
      return "";
  }
}
export function describe(expr: string) {
  const s = parse(expr);
  switch (s.mode) {
    case "manual":
      return "Manuell";
    case "hourly":
      return "Stündlich, Minute " + s.time.slice(3);
    case "daily":
      return "Täglich, " + s.time + " Uhr";
    case "weekly": {
      const days = [...s.days].sort();
      const name =
        days.join() === "1,2,3,4,5"
          ? "Mo–Fr"
          : days.map((d) => weekdays[d]).join(", ");
      return name + ", " + s.time + " Uhr";
    }
    case "monthly":
      return "Monatlich am " + s.day + "., " + s.time + " Uhr";
    default:
      return expr;
  }
}
const names: Record<string, number> = {};
["sun", "mon", "tue", "wed", "thu", "fri", "sat"].forEach(
  (n, i) => (names[n] = i),
);
function field(text: string, min: number, max: number): Set<number> | null {
  const out = new Set<number>();
  for (const part of text.split(",")) {
    const m = /^(\*|\?|\w+)(?:-(\w+))?(?:\/(\d+))?$/.exec(part);
    if (!m) return null;
    const read = (v: string) => names[v.toLowerCase()] ?? Number(v);
    const all = m[1] === "*" || m[1] === "?";
    const from = all ? min : read(m[1]);
    const to = all ? max : m[2] ? read(m[2]) : m[3] ? max : from;
    const step = Number(m[3] ?? 1);
    if (![from, to].every((n) => n >= min && n <= max) || !step) return null;
    for (let i = from; i <= to; i += step) out.add(i);
  }
  return out;
}
// Startzeiten eines Tages. null: der Ausdruck lässt sich hier nicht vorausberechnen.
export function startsOn(expr: string, day: Date): string[] | null {
  const parts = (aliases[expr.trim()] ?? expr.trim()).split(/\s+/);
  if (parts.length !== 5) return expr.trim() ? null : [];
  const minutes = field(parts[0], 0, 59),
    hours = field(parts[1], 0, 23),
    dom = field(parts[2], 1, 31),
    months = field(parts[3], 1, 12),
    dow = field(parts[4], 0, 7);
  if (!minutes || !hours || !dom || !months || !dow) return null;
  if (!months.has(day.getMonth() + 1)) return [];
  const star = (s: string) => s.startsWith("*") || s === "?";
  const a = dom.has(day.getDate()),
    b = dow.has(day.getDay()) || (day.getDay() === 0 && dow.has(7));
  // Sind Tag und Wochentag angegeben, genügt einer von beiden (Cron-Regel)
  if (!(star(parts[2]) || star(parts[4]) ? a && b : a || b)) return [];
  return [...hours].flatMap((h) =>
    [...minutes].map((m) => two(h) + ":" + two(m)),
  );
}
