import { useEffect, useRef } from "react";
import { BarChart, LineChart, PieChart, ScatterChart } from "echarts/charts";
import {
  GridComponent,
  LegendComponent,
  TitleComponent,
  TooltipComponent,
} from "echarts/components";
import * as echarts from "echarts/core";
import type { EChartsCoreOption } from "echarts/core";
import { CanvasRenderer } from "echarts/renderers";

import type { ChartType, QueryExecuteResponse } from "./api";
import { withSafeTooltip } from "./echartsSafety";

echarts.use([
  BarChart,
  LineChart,
  PieChart,
  ScatterChart,
  GridComponent,
  TooltipComponent,
  LegendComponent,
  TitleComponent,
  CanvasRenderer,
]);

const SERIES_PALETTE = [
  "#4f46e5",
  "#059669",
  "#d97706",
  "#dc2626",
  "#0284c7",
  "#7c3aed",
  "#0f766e",
  "#be123c",
];

function toNumeric(value: unknown): number {
  if (typeof value === "number" && Number.isFinite(value)) {
    return value;
  }
  if (typeof value === "string" && value.trim().length > 0) {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) {
      return parsed;
    }
  }
  return 0;
}

function formatDisplay(value: unknown): string {
  if (value === null || value === undefined) {
    return "—";
  }
  if (typeof value === "number" && Number.isFinite(value)) {
    return value.toLocaleString();
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed.length > 0 && /^-?\d+(\.\d+)?$/.test(trimmed)) {
      const parsed = Number(trimmed);
      if (Number.isFinite(parsed)) {
        return parsed.toLocaleString();
      }
    }
    return value;
  }
  if (typeof value === "object") {
    return JSON.stringify(value);
  }
  return String(value);
}

function isNumericArrowType(arrowType: string): boolean {
  const lower = arrowType.toLowerCase();
  return (
    lower.includes("int") ||
    lower.includes("float") ||
    lower.includes("double") ||
    lower.includes("decimal")
  );
}

function inferColumnSplit(data: QueryExecuteResponse): {
  dimIdx: number | null;
  metricIndices: number[];
} {
  if (data.columns.length === 0) {
    return { dimIdx: null, metricIndices: [] };
  }
  if (data.columns.length === 1) {
    return { dimIdx: null, metricIndices: [0] };
  }

  const metricIndices: number[] = [];
  let dimIdx: number | null = null;
  data.columns.forEach((col, idx) => {
    if (isNumericArrowType(col.arrowType)) {
      metricIndices.push(idx);
    } else if (dimIdx === null) {
      dimIdx = idx;
    }
  });

  if (dimIdx === null) {
    // All columns are numeric: use the first column as category/x-axis.
    return {
      dimIdx: 0,
      metricIndices: data.columns.slice(1).map((_, i) => i + 1),
    };
  }
  if (metricIndices.length === 0) {
    return {
      dimIdx: 0,
      metricIndices: data.columns.slice(1).map((_, i) => i + 1),
    };
  }
  return { dimIdx, metricIndices };
}

function buildOption(
  chartType: ChartType,
  data: QueryExecuteResponse,
  extraOptions?: Record<string, unknown>,
): EChartsCoreOption {
  const { dimIdx, metricIndices } = inferColumnSplit(data);
  const categories =
    dimIdx !== null
      ? data.rows.map((row) => String(row[dimIdx] ?? "NULL"))
      : data.rows.map((_, idx) => `#${idx + 1}`);

  let baseOption: EChartsCoreOption;

  if (chartType === "pie") {
    const valueIdx = metricIndices[0] ?? (dimIdx !== null ? dimIdx : 0);
    const seriesName = data.columns[valueIdx]?.name ?? "Value";
    baseOption = {
      color: SERIES_PALETTE,
      tooltip: { trigger: "item" },
      legend: { bottom: 0, type: "scroll" },
      series: [
        {
          name: seriesName,
          type: "pie",
          radius: ["35%", "68%"],
          center: ["50%", "44%"],
          data: data.rows.map((row, idx) => ({
            name: categories[idx] ?? `#${idx + 1}`,
            value: toNumeric(row[valueIdx]),
          })),
        },
      ],
    };
  } else if (chartType === "scatter") {
    const xIdx = dimIdx ?? 0;
    const yIdx = metricIndices[0] ?? (data.columns.length > 1 ? 1 : 0);
    baseOption = {
      color: SERIES_PALETTE,
      tooltip: { trigger: "item" },
      grid: { left: 48, right: 20, top: 24, bottom: 38, containLabel: true },
      xAxis: { type: "value", name: data.columns[xIdx]?.name ?? "X" },
      yAxis: { type: "value", name: data.columns[yIdx]?.name ?? "Y" },
      series: [
        {
          type: "scatter",
          name: data.columns[yIdx]?.name ?? "Series",
          data: data.rows.map((row) => [toNumeric(row[xIdx]), toNumeric(row[yIdx])]),
        },
      ],
    };
  } else {
    const seriesType = chartType === "bar" ? "bar" : "line";
    baseOption = {
      color: SERIES_PALETTE,
      tooltip: { trigger: "axis" },
      legend:
        metricIndices.length > 1 ? { top: 0, type: "scroll" } : { show: false },
      grid: {
        left: 16,
        right: 20,
        top: metricIndices.length > 1 ? 36 : 16,
        bottom: 12,
        containLabel: true,
      },
      xAxis: {
        type: "category",
        data: categories,
        axisLabel: { hideOverlap: true },
      },
      yAxis: { type: "value" },
      series: metricIndices.map((mIdx) => ({
        name: data.columns[mIdx]?.name ?? `metric_${mIdx}`,
        type: seriesType,
        smooth: chartType === "line" || chartType === "area",
        areaStyle: chartType === "area" ? { opacity: 0.25 } : undefined,
        data: data.rows.map((row) => toNumeric(row[mIdx])),
      })),
    };
  }

  if (extraOptions && Object.keys(extraOptions).length > 0) {
    return withSafeTooltip({ ...baseOption, ...extraOptions });
  }
  return withSafeTooltip(baseOption);
}

export interface EChartCardProps {
  chartType: ChartType;
  data: QueryExecuteResponse | null;
  loading?: boolean;
  error?: { code: string; message: string } | null;
  echartsOptions?: Record<string, unknown> | undefined;
  height?: number;
}

export function EChartCard({
  chartType,
  data,
  loading = false,
  error = null,
  echartsOptions,
  height = 240,
}: EChartCardProps): React.JSX.Element {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const instanceRef = useRef<echarts.ECharts | null>(null);
  const usesCanvas =
    chartType === "bar" ||
    chartType === "line" ||
    chartType === "area" ||
    chartType === "pie" ||
    chartType === "scatter";

  useEffect(() => {
    if (!usesCanvas || !data || data.rows.length === 0 || !containerRef.current) {
      if (instanceRef.current) {
        instanceRef.current.dispose();
        instanceRef.current = null;
      }
      return;
    }

    const el = containerRef.current;
    // The container unmounts while loading/error/empty states render, so an existing
    // instance may be bound to a detached node; re-create it on the live container.
    if (instanceRef.current && instanceRef.current.getDom() !== el) {
      instanceRef.current.dispose();
      instanceRef.current = null;
    }
    const chart = instanceRef.current ?? echarts.init(el, undefined, { renderer: "canvas" });
    instanceRef.current = chart;
    chart.setOption(buildOption(chartType, data, echartsOptions), true);

    const observer = new ResizeObserver(() => {
      chart.resize();
    });
    observer.observe(el);

    return () => {
      observer.disconnect();
    };
  }, [usesCanvas, chartType, data, echartsOptions, loading, error]);

  useEffect(() => {
    return () => {
      if (instanceRef.current) {
        instanceRef.current.dispose();
        instanceRef.current = null;
      }
    };
  }, []);

  if (error) {
    return (
      <div
        role="alert"
        className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-800"
      >
        <span className="mr-1.5 rounded bg-red-100 px-1 py-0.5 font-mono font-semibold text-red-900">
          {error.code}
        </span>
        <span>{error.message}</span>
      </div>
    );
  }

  if (loading) {
    return (
      <div
        className="flex items-center justify-center rounded-md bg-slate-50 text-xs text-slate-500"
        style={{ height }}
      >
        Loading chart data…
      </div>
    );
  }

  if (!data || data.rows.length === 0) {
    return (
      <div
        className="flex items-center justify-center rounded-md border border-dashed border-slate-200 bg-slate-50 text-xs text-slate-500"
        style={{ height }}
      >
        No data returned.
      </div>
    );
  }

  if (chartType === "kpi") {
    const firstRow = data.rows[0] ?? [];
    const { metricIndices } = inferColumnSplit(data);
    const valIdx = metricIndices[0] ?? 0;
    const colName = data.columns[valIdx]?.name ?? "Metric";
    const value = firstRow[valIdx];
    return (
      <div
        className="flex flex-col items-start justify-center gap-1 rounded-md bg-slate-50 px-5 py-4"
        style={{ minHeight: Math.min(height, 140) }}
      >
        <span className="text-xs font-medium uppercase tracking-wide text-slate-500">
          {colName}
        </span>
        <span
          data-testid="kpi-value"
          className="text-3xl font-bold tracking-tight text-slate-900 tabular-nums"
        >
          {formatDisplay(value)}
        </span>
        <span className="text-[11px] text-slate-500">
          {data.rowCount} row(s) · {data.elapsedMs} ms
        </span>
      </div>
    );
  }

  if (chartType === "table") {
    return (
      <div className="max-h-72 overflow-auto rounded-md border border-slate-200">
        <table className="w-full border-collapse text-left text-xs">
          <thead className="sticky top-0 bg-slate-50">
            <tr className="border-b border-slate-200">
              {data.columns.map((col, idx) => (
                <th
                  key={`${col.name}-${idx}`}
                  className="whitespace-nowrap px-3 py-2 font-semibold text-slate-700"
                >
                  {col.name}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {data.rows.map((row, rIdx) => (
              <tr key={rIdx} className="border-b border-slate-100 last:border-0">
                {row.map((cell, cIdx) => (
                  <td
                    key={cIdx}
                    className={`whitespace-nowrap px-3 py-1.5 font-mono ${
                      cell === null ? "italic text-slate-400" : "text-slate-800"
                    }`}
                  >
                    {cell === null ? "NULL" : formatDisplay(cell)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    );
  }

  return (
    <div className="flex flex-col gap-1">
      <div ref={containerRef} style={{ width: "100%", height }} />
      <div className="flex items-center justify-between text-[11px] text-slate-500">
        <span>
          {data.rowCount} row(s) · {data.elapsedMs} ms
        </span>
        {data.truncated && (
          <span className="rounded bg-amber-100 px-1.5 py-0.5 font-medium text-amber-800">
            Truncated
          </span>
        )}
      </div>
    </div>
  );
}
