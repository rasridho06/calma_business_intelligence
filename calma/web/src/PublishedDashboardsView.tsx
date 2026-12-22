import { useCallback, useEffect, useMemo, useState } from "react";

import {
  ApiError,
  getPublishedChartData,
  getWorkspace,
} from "./api";
import type {
  ChartDef,
  DashboardDef,
  DashboardFilterDef,
  QueryExecuteResponse,
  RuntimeFilterInput,
  WorkspaceAssetDto,
} from "./api";
import { EChartCard } from "./EChartCard";

function toErrorInfo(cause: unknown): { code: string; message: string } {
  if (cause instanceof ApiError) {
    return { code: cause.code, message: cause.message };
  }
  if (cause instanceof Error) {
    return { code: "ERROR", message: cause.message };
  }
  return { code: "ERROR", message: "unexpected error" };
}

function chartKey(dashboardCommitId: string | null | undefined, chartId: string): string {
  return `${dashboardCommitId ?? "head"}::${chartId}`;
}

function formatFilterInputValue(value: unknown): string {
  if (value === undefined || value === null) {
    return "";
  }
  if (Array.isArray(value)) {
    return value.map((item) => String(item)).join(", ");
  }
  return String(value);
}

function parseFilterValue(
  def: DashboardFilterDef,
  raw: string,
): { value: unknown; error?: string } {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return { value: null };
  }
  if (def.operator === "in") {
    const items = trimmed
      .split(",")
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
    return { value: items.length > 0 ? items : null };
  }
  if (def.operator === "between") {
    const parts = trimmed.split(",").map((s) => s.trim());
    if (parts.length !== 2 || !parts[0] || !parts[1]) {
      return {
        value: null,
        error: `Filter "${def.id}" expects two comma-separated values (min, max).`,
      };
    }
    return { value: [parts[0], parts[1]] };
  }
  return { value: trimmed };
}

function colSpanClass(w: number): string {
  const clamped = Math.max(1, Math.min(12, Math.round(w)));
  const map: Record<number, string> = {
    1: "md:col-span-1",
    2: "md:col-span-2",
    3: "md:col-span-3",
    4: "md:col-span-4",
    5: "md:col-span-5",
    6: "md:col-span-6",
    7: "md:col-span-7",
    8: "md:col-span-8",
    9: "md:col-span-9",
    10: "md:col-span-10",
    11: "md:col-span-11",
    12: "md:col-span-12",
  };
  return map[clamped] ?? "md:col-span-6";
}

interface ChartLoadState {
  loading: boolean;
  data: QueryExecuteResponse | null;
  error: { code: string; message: string } | null;
}

export function PublishedDashboardsView(): React.JSX.Element {
  const [dashboards, setDashboards] = useState<WorkspaceAssetDto<DashboardDef>[]>([]);
  const [charts, setCharts] = useState<WorkspaceAssetDto<ChartDef>[]>([]);
  const [selectedDashboardId, setSelectedDashboardId] = useState<string>("");
  const [loading, setLoading] = useState<boolean>(true);
  const [error, setError] = useState<{ code: string; message: string } | null>(null);
  const [filterDrafts, setFilterDrafts] = useState<Record<string, string>>({});
  const [filterError, setFilterError] = useState<string | null>(null);
  const [chartStates, setChartStates] = useState<Record<string, ChartLoadState>>({});

  const refreshWorkspace = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const ws = await getWorkspace("published");
      setDashboards(ws.dashboards);
      setCharts(ws.charts);
      setSelectedDashboardId((prev) =>
        prev && ws.dashboards.some((d) => d.id === prev)
          ? prev
          : (ws.dashboards[0]?.id ?? ""),
      );
    } catch (cause) {
      setError(toErrorInfo(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshWorkspace();
  }, [refreshWorkspace]);

  const activeDashboard = useMemo(
    () => dashboards.find((d) => d.id === selectedDashboardId) ?? null,
    [dashboards, selectedDashboardId],
  );

  // Key strictly by `(id, publishedCommitId)` / `blobHash` so two dashboards
  // pinning different versions of the same chart never collide.
  const chartLookup = useMemo(() => {
    const byIdAndCommit = new Map<string, WorkspaceAssetDto<ChartDef>>();
    const byId = new Map<string, WorkspaceAssetDto<ChartDef>>();
    for (const c of charts) {
      byIdAndCommit.set(chartKey(c.publishedCommitId, c.id), c);
      if (!byId.has(c.id)) {
        byId.set(c.id, c);
      }
    }
    return { byIdAndCommit, byId };
  }, [charts]);

  // Seed filter inputs from the active dashboard's pinned default values.
  useEffect(() => {
    if (!activeDashboard) {
      setFilterDrafts({});
      setFilterError(null);
      return;
    }
    const next: Record<string, string> = {};
    for (const f of activeDashboard.definition.filters) {
      next[f.id] = formatFilterInputValue(f.defaultValue);
    }
    setFilterDrafts(next);
    setFilterError(null);
  }, [activeDashboard]);

  const loadChartsForDashboard = useCallback(
    async (
      dashboard: WorkspaceAssetDto<DashboardDef>,
      filters: RuntimeFilterInput[],
    ) => {
      const pinnedCommit = dashboard.publishedCommitId ?? null;
      const items = dashboard.definition.layout;
      if (items.length === 0) {
        setChartStates({});
        return;
      }

      setChartStates((prev) => {
        const next = { ...prev };
        for (const item of items) {
          const key = `${dashboard.id}::${pinnedCommit ?? "head"}::${item.chartId}`;
          next[key] = { loading: true, data: prev[key]?.data ?? null, error: null };
        }
        return next;
      });

      await Promise.all(
        items.map(async (item) => {
          const key = `${dashboard.id}::${pinnedCommit ?? "head"}::${item.chartId}`;
          try {
            const response = await getPublishedChartData(dashboard.id, item.chartId, {
              filters,
            });
            setChartStates((prev) => ({
              ...prev,
              [key]: { loading: false, data: response, error: null },
            }));
          } catch (cause) {
            setChartStates((prev) => ({
              ...prev,
              [key]: { loading: false, data: null, error: toErrorInfo(cause) },
            }));
          }
        }),
      );
    },
    [],
  );

  useEffect(() => {
    if (!activeDashboard) {
      return;
    }
    void loadChartsForDashboard(activeDashboard, []);
  }, [activeDashboard, loadChartsForDashboard]);

  function onApplyFilters(): void {
    if (!activeDashboard) {
      return;
    }
    const runtimeFilters: RuntimeFilterInput[] = [];
    for (const def of activeDashboard.definition.filters) {
      const raw = filterDrafts[def.id] ?? "";
      const parsed = parseFilterValue(def, raw);
      if (parsed.error) {
        setFilterError(parsed.error);
        return;
      }
      if (parsed.value !== null) {
        runtimeFilters.push({ filterId: def.id, value: parsed.value });
      }
    }
    setFilterError(null);
    void loadChartsForDashboard(activeDashboard, runtimeFilters);
  }

  const orderedLayout = useMemo(() => {
    if (!activeDashboard) {
      return [];
    }
    return [...activeDashboard.definition.layout].sort((a, b) =>
      a.y !== b.y ? a.y - b.y : a.x - b.x,
    );
  }, [activeDashboard]);

  return (
    <section
      aria-labelledby="published-dashboards-heading"
      className="flex flex-col gap-4 rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
    >
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2
            id="published-dashboards-heading"
            className="text-base font-semibold text-slate-900"
          >
            Published Dashboards
          </h2>
          <p className="text-xs text-slate-500">
            Strictly pinned to each dashboard&apos;s published commit snapshot.
          </p>
        </div>
        <button
          type="button"
          onClick={() => {
            void refreshWorkspace();
          }}
          disabled={loading}
          className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 shadow-sm hover:bg-slate-50 disabled:opacity-60"
        >
          {loading ? "Refreshing…" : "Refresh"}
        </button>
      </div>

      {error !== null && (
        <div
          role="alert"
          className="rounded-md border border-red-200 bg-red-50 px-3.5 py-2.5 text-sm text-red-800"
        >
          <span className="mr-2 rounded bg-red-100 px-1.5 py-0.5 font-mono text-xs font-semibold text-red-900">
            {error.code}
          </span>
          <span>{error.message}</span>
        </div>
      )}

      {!loading && dashboards.length === 0 ? (
        <p className="rounded-md border border-slate-200 bg-slate-50 px-4 py-6 text-center text-sm text-slate-600">
          No dashboards have been published yet.
        </p>
      ) : (
        dashboards.length > 0 && (
          <div className="flex flex-col gap-4">
            <div className="flex flex-wrap items-center gap-2 border-b border-slate-200 pb-3">
              {dashboards.map((dash) => {
                const selected = dash.id === activeDashboard?.id;
                return (
                  <button
                    key={`${dash.id}::${dash.blobHash}`}
                    type="button"
                    onClick={() => setSelectedDashboardId(dash.id)}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      selected
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    {dash.definition.title}
                  </button>
                );
              })}
            </div>

            {activeDashboard && (
              <div className="flex flex-col gap-4">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div>
                    <h3
                      data-testid="published-dashboard-title"
                      className="text-lg font-semibold text-slate-900"
                    >
                      {activeDashboard.definition.title}
                    </h3>
                    {activeDashboard.definition.description && (
                      <p className="text-sm text-slate-600">
                        {activeDashboard.definition.description}
                      </p>
                    )}
                  </div>
                  <div className="flex flex-wrap items-center gap-2 text-xs text-slate-500">
                    {activeDashboard.publishedCommitId && (
                      <span className="rounded-full bg-emerald-50 px-2.5 py-0.5 font-mono font-medium text-emerald-700 ring-1 ring-emerald-200">
                        pinned · {activeDashboard.publishedCommitId.slice(0, 8)}
                      </span>
                    )}
                    <span>{activeDashboard.updatedAt}</span>
                  </div>
                </div>

                {activeDashboard.definition.filters.length > 0 && (
                  <div className="flex flex-wrap items-end gap-3 rounded-md border border-slate-200 bg-slate-50 p-3">
                    {activeDashboard.definition.filters.map((f) => (
                      <label
                        key={f.id}
                        className="flex min-w-44 flex-col gap-1 text-xs font-medium text-slate-700"
                      >
                        <span>
                          {f.column}{" "}
                          <span className="font-mono text-[10px] text-slate-500">
                            ({f.operator})
                          </span>
                        </span>
                        <input
                          type="text"
                          value={filterDrafts[f.id] ?? ""}
                          onChange={(e) =>
                            setFilterDrafts((prev) => ({
                              ...prev,
                              [f.id]: e.target.value,
                            }))
                          }
                          placeholder={
                            f.operator === "in"
                              ? "val1, val2"
                              : f.operator === "between"
                                ? "min, max"
                                : "value"
                          }
                          className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-sm text-slate-900"
                        />
                      </label>
                    ))}
                    <button
                      type="button"
                      onClick={onApplyFilters}
                      className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-indigo-700"
                    >
                      Apply filters
                    </button>
                    {filterError && (
                      <p role="alert" className="w-full text-xs text-red-700">
                        {filterError}
                      </p>
                    )}
                  </div>
                )}

                {orderedLayout.length === 0 ? (
                  <p className="rounded-md border border-dashed border-slate-200 bg-slate-50 px-4 py-6 text-center text-sm text-slate-500">
                    This published dashboard has no charts attached.
                  </p>
                ) : (
                  <div className="grid grid-cols-1 gap-4 md:grid-cols-12">
                    {orderedLayout.map((item) => {
                      const pinnedCommit = activeDashboard.publishedCommitId ?? null;
                      const chart =
                        chartLookup.byIdAndCommit.get(
                          chartKey(pinnedCommit, item.chartId),
                        ) ?? chartLookup.byId.get(item.chartId);
                      const stateKey = `${activeDashboard.id}::${pinnedCommit ?? "head"}::${item.chartId}`;
                      const loadState = chartStates[stateKey] ?? {
                        loading: true,
                        data: null,
                        error: null,
                      };
                      const chartHeight = Math.max(160, Math.min(420, item.h * 64));

                      return (
                        <article
                          key={`${activeDashboard.id}::${pinnedCommit ?? "head"}::${chart?.blobHash ?? item.chartId}`}
                          data-testid={`published-widget-${item.chartId}`}
                          className={`flex min-w-0 flex-col gap-2 rounded-lg border border-slate-200 bg-white p-4 shadow-sm ${colSpanClass(item.w)}`}
                        >
                          <div className="flex items-start justify-between gap-2">
                            <div className="min-w-0">
                              <h4 className="truncate text-sm font-semibold text-slate-900">
                                {chart?.definition.name ?? item.chartId}
                              </h4>
                              {chart?.definition.description && (
                                <p className="truncate text-xs text-slate-500">
                                  {chart.definition.description}
                                </p>
                              )}
                            </div>
                            {chart && (
                              <span className="shrink-0 rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] uppercase text-slate-600">
                                {chart.definition.chartType}
                              </span>
                            )}
                          </div>
                          <EChartCard
                            chartType={chart?.definition.chartType ?? "table"}
                            data={loadState.data}
                            loading={loadState.loading}
                            error={loadState.error}
                            echartsOptions={chart?.definition.echartsOptions}
                            height={chartHeight}
                          />
                        </article>
                      );
                    })}
                  </div>
                )}
              </div>
            )}
          </div>
        )
      )}
    </section>
  );
}
