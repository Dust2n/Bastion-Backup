import { useEffect, useRef } from "react";
import { init, use, graphic } from "echarts/core";
import { LineChart } from "echarts/charts";
import { GridComponent, TooltipComponent } from "echarts/components";
import { SVGRenderer } from "echarts/renderers";
use([LineChart, GridComponent, TooltipComponent, SVGRenderer]);
export default function Chart({
  labels,
  values,
  unit,
  second,
  large = false,
}: {
  labels: string[];
  values: number[];
  unit: string;
  second?: number[];
  large?: boolean;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const node = ref.current!,
      chart = init(node, undefined, { renderer: "svg" });
    const fontFamily = getComputedStyle(node).fontFamily;
    // Beschriftung im Verhältnis zur übrigen Schrift
    const rem = parseFloat(getComputedStyle(document.documentElement).fontSize);
    const axis = {
      fontFamily,
      fontSize: 0.8125 * rem,
      // Merkfarbe: style.css ersetzt sie durch --muted, passend zum Farbschema
      color: "#7d8796",
    };
    chart.setOption({
      animation: false,
      grid: {
        top: large ? 16 : 6,
        bottom: 24,
        left: large ? 72 : 2,
        right: large ? 12 : 2,
      },
      tooltip: {
        trigger: "axis",
        renderMode: "richText",
        backgroundColor: "#1c2330",
        borderColor: "#475063",
        padding: [8, 11],
        textStyle: {
          color: "#ffffff",
          fontSize: 0.875 * rem,
          fontFamily,
        },
        valueFormatter: (x: number) => x.toLocaleString("de-DE") + " " + unit,
      },
      xAxis: {
        type: "category",
        data: labels,
        boundaryGap: false,
        axisTick: { show: false },
        axisLine: { show: false },
        axisLabel: {
          ...axis,
          interval: large ? 0 : Math.floor(labels.length / 2) - 1,
          showMaxLabel: true,
          alignMinLabel: "left",
          alignMaxLabel: "right",
          margin: 10,
        },
      },
      yAxis: {
        type: "value",
        show: large,
        min: 0,
        max: large
          ? Math.max(1, Math.ceil(Math.max(...values) * 1.2))
          : Math.max(1, ...values, ...(second ?? [])) * 1.1,
        splitNumber: 8,
        axisLabel: {
          ...axis,
          formatter: "{value} " + unit,
          margin: 15,
        },
        splitLine: { lineStyle: { type: "dotted", color: "#91919966" } },
      },
      series: [values, ...(second ? [second] : [])].map((data, i) => {
        const color = i ? "#3779e9" : "#f56523";
        return {
          type: "line",
          data,
          smooth: 0.36,
          name: second ? (i ? "Empfang" : "Versand") : undefined,
          showSymbol: values.length === 1,
          symbol: "circle",
          symbolSize: 7,
          itemStyle: { color },
          lineStyle: { width: 2.2, color },
          areaStyle: {
            color: new graphic.LinearGradient(0, 0, 0, 1, [
              { offset: 0, color: color + "3d" },
              { offset: 1, color: color + "04" },
            ]),
          },
        };
      }),
    });
    const resize = new ResizeObserver(() => chart.resize());
    resize.observe(node);
    return () => {
      resize.disconnect();
      chart.dispose();
    };
  }, [labels, values, second, large, unit]);
  return (
    <div
      ref={ref}
      className="chart"
      role="img"
      aria-label={labels
        .map((l, i) => l + " " + values[i] + " " + unit)
        .join(", ")}
    />
  );
}
