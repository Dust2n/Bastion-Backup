import { useMemo, type ReactNode } from "react";
import { useApp } from "./app";
import Chart from "./Chart";
import { gigabytes, number, type Data } from "./model";

// Mehr Punkte als Pixel bringen nichts: gleich lange Abschnitte mitteln
function thin(list: Data["metrics"], limit = 60) {
  const step = Math.ceil(list.length / limit);
  if (step < 2) return list;
  const out: Data["metrics"] = [];
  for (let i = list.length; i > 0; i -= step) {
    const part = list.slice(Math.max(0, i - step), i);
    const mean = (key: keyof (typeof part)[number]) =>
      part.reduce((n, x) => n + x[key], 0) / part.length;
    out.unshift({
      at: part[part.length - 1].at,
      cpu_percent: mean("cpu_percent"),
      ram_used_bytes: mean("ram_used_bytes"),
      ram_total_bytes: part[part.length - 1].ram_total_bytes,
      tx_bytes_per_second: mean("tx_bytes_per_second"),
      rx_bytes_per_second: mean("rx_bytes_per_second"),
    });
  }
  return out;
}
const mbit = (bytes: number) => {
  const n = (bytes * 8) / 1e6;
  return number(n, n < 10 ? 1 : 0);
};
export default function Load() {
  const samples = useApp().d.metrics;
  const plots = useMemo(() => {
    const list = thin(samples);
    const round = (n: number) => Math.round(n * 10) / 10;
    return {
      labels: list.map((s) =>
        new Date(s.at * 1000).toLocaleTimeString("de-DE", {
          hour: "2-digit",
          minute: "2-digit",
        }),
      ),
      cpu: list.map((s) => round(s.cpu_percent)),
      ram: list.map((s) => round(gigabytes(s.ram_used_bytes))),
      tx: list.map((s) => round((s.tx_bytes_per_second * 8) / 1e6)),
      rx: list.map((s) => round((s.rx_bytes_per_second * 8) / 1e6)),
    };
  }, [samples]);
  const last = samples[samples.length - 1];
  const rows = last && [
    ["CPU", number(last.cpu_percent, 0) + " %", "%", plots.cpu],
    [
      "RAM",
      number(gigabytes(last.ram_used_bytes), 1) +
        " / " +
        number(gigabytes(last.ram_total_bytes), 1) +
        " GB",
      "GB",
      plots.ram,
    ],
    [
      "Netzwerk",
      <>
        <i className="key" />↑ {mbit(last.tx_bytes_per_second)} Mbit/s
        <i className="key blue" />↓ {mbit(last.rx_bytes_per_second)} Mbit/s
      </>,
      "Mbit/s",
      plots.tx,
    ],
  ];
  return (
    <div className="plots">
      {rows
        ? (rows as [string, ReactNode, string, number[]][]).map(
            ([name, value, unit, values], i) => (
              <div key={name}>
                <span>{name}</span>
                <b>{value}</b>
                <Chart
                  labels={plots.labels}
                  values={values}
                  second={i === 2 ? plots.rx : undefined}
                  unit={unit}
                />
              </div>
            ),
          )
        : ["CPU", "RAM", "Netzwerk"].map((name) => (
            <div key={name}>
              <span>{name}</span>
              <p>Keine Messwerte verfügbar</p>
            </div>
          ))}
    </div>
  );
}
