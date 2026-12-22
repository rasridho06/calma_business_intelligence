import { useCallback, useEffect, useMemo, useState } from "react";

import {
  ApiError,
  createCommit,
  getHeadChartData,
  getWorkspace,
  listCommits,
  previewDataset,
  publishDashboard,
  unpublishDashboard,
} from "./api";
import type {
  AssetKind,
  AssetMutation,
  AssetTarget,
  ChartDef,
  ChartType,
  CommitDto,
  ConnectorDto,
  DashboardDef,
  DashboardFilterDef,
  DatasetDef,
  DatasetPreviewResponse,
  FilterOperator,
  MetricDef,
  QueryExecuteResponse,
  TimeGrain,
  WorkspaceResponse,
} from "./api";
import { EChartCard } from "./EChartCard";
import {
  applyDraftMutation,
  createUndoRedoState,
  discardDrafts,
  markCommitted,
  redoDraft,
  undoDraft,
} from "./undoRedo";
import type { UndoRedoState } from "./undoRedo";
import { CommitModal, VcsDrawer } from "./VcsDrawer";

type StudioTab = "dashboards" | "charts" | "metrics" | "datasets" | "vcs";

interface DraftEntry<T> {
  id: string;
  definition: T;
  baseBlobHash: string | null;
  publishedCommitId?: string | null | undefined;
  warnings?: string[] | undefined;
}

interface WorkspaceDraft {
  datasets: Record<string, DraftEntry<DatasetDef>>;
  metrics: Record<string, DraftEntry<MetricDef>>;
  charts: Record<string, DraftEntry<ChartDef>>;
  dashboards: Record<string, DraftEntry<DashboardDef>>;
}

function emptyDraft(): WorkspaceDraft {
  return { datasets: {}, metrics: {}, charts: {}, dashboards: {} };
}

function workspaceToDraft(ws: WorkspaceResponse): WorkspaceDraft {
  const datasets: Record<string, DraftEntry<DatasetDef>> = {};
  for (const d of ws.datasets) {
    datasets[d.id] = {
      id: d.id,
      definition: d.definition,
      baseBlobHash: d.blobHash,
      warnings: d.warnings,
    };
  }
  const metrics: Record<string, DraftEntry<MetricDef>> = {};
  for (const m of ws.metrics) {
    metrics[m.id] = { id: m.id, definition: m.definition, baseBlobHash: m.blobHash };
  }
  const charts: Record<string, DraftEntry<ChartDef>> = {};
  for (const c of ws.charts) {
    charts[c.id] = { id: c.id, definition: c.definition, baseBlobHash: c.blobHash };
  }
  const dashboards: Record<string, DraftEntry<DashboardDef>> = {};
  for (const d of ws.dashboards) {
    dashboards[d.id] = {
      id: d.id,
      definition: d.definition,
      baseBlobHash: d.blobHash,
      publishedCommitId: d.publishedCommitId ?? null,
    };
  }
  return { datasets, metrics, charts, dashboards };
}

function stableStringify(value: unknown): string {
  if (value === null || value === undefined) {
    return "null";
  }
  if (typeof value !== "object") {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => stableStringify(item)).join(",")}]`;
  }
  const obj = value as Record<string, unknown>;
  const keys = Object.keys(obj)
    .filter((k) => obj[k] !== undefined)
    .sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${stableStringify(obj[k])}`).join(",")}}`;
}

function diffSection<T>(
  assetType: AssetKind,
  base: Record<string, DraftEntry<T>>,
  draft: Record<string, DraftEntry<T>>,
  out: AssetMutation[],
): void {
  const keys = new Set([...Object.keys(base), ...Object.keys(draft)]);
  for (const id of Array.from(keys).sort()) {
    const before = base[id];
    const after = draft[id];
    if (!before && after) {
      out.push({
        assetType,
        assetId: id,
        action: "create",
        baseBlobHash: null,
        payload: after.definition,
      });
    } else if (before && !after) {
      out.push({
        assetType,
        assetId: id,
        action: "delete",
        baseBlobHash: before.baseBlobHash,
        payload: null,
      });
    } else if (
      before &&
      after &&
      stableStringify(before.definition) !== stableStringify(after.definition)
    ) {
      out.push({
        assetType,
        assetId: id,
        action: "update",
        baseBlobHash: before.baseBlobHash,
        payload: after.definition,
      });
    }
  }
}

function computeMutations(base: WorkspaceDraft, draft: WorkspaceDraft): AssetMutation[] {
  const out: AssetMutation[] = [];
  diffSection("dataset", base.datasets, draft.datasets, out);
  diffSection("metric", base.metrics, draft.metrics, out);
  diffSection("chart", base.charts, draft.charts, out);
  diffSection("dashboard", base.dashboards, draft.dashboards, out);
  return out;
}

function slugifyId(prefix: string, name: string, existing: Record<string, unknown>): string {
  const cleaned = name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
  const base = cleaned || `${prefix}-1`;
  if (!(base in existing)) {
    return base;
  }
  let idx = 2;
  while (`${base}-${idx}` in existing) {
    idx += 1;
  }
  return `${base}-${idx}`;
}

function toErrorInfo(cause: unknown): { code: string; message: string; details?: unknown } {
  if (cause instanceof ApiError) {
    return { code: cause.code, message: cause.message, details: cause.details };
  }
  if (cause instanceof Error) {
    return { code: "ERROR", message: cause.message };
  }
  return { code: "ERROR", message: "unexpected error" };
}

const CHART_TYPES: ChartType[] = ["bar", "line", "area", "pie", "scatter", "table", "kpi"];
const TIME_GRAINS: TimeGrain[] = ["hour", "day", "week", "month", "quarter", "year"];
const FILTER_OPERATORS: FilterOperator[] = ["eq", "in", "gte", "lte", "between"];

function isTextEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  if (target.isContentEditable) {
    return true;
  }
  if (target instanceof HTMLTextAreaElement) {
    return true;
  }
  if (target instanceof HTMLInputElement) {
    const t = target.type.toLowerCase();
    return t === "text" || t === "search" || t === "email" || t === "password" || t === "url";
  }
  return false;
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

function formatCell(value: unknown): string {
  if (value === null || value === undefined) {
    return "NULL";
  }
  if (typeof value === "object") {
    return JSON.stringify(value);
  }
  return String(value);
}

export function BiStudioPanel({
  connectors,
  active = true,
}: {
  connectors: ConnectorDto[];
  /** False while the panel is kept mounted but hidden behind another App tab. */
  active?: boolean;
}): React.JSX.Element {
  const [subTab, setSubTab] = useState<StudioTab>("dashboards");
  const [history, setHistory] = useState<UndoRedoState<WorkspaceDraft>>(() =>
    createUndoRedoState(emptyDraft()),
  );
  const [headCommitId, setHeadCommitId] = useState<string | null>(null);
  const [commits, setCommits] = useState<CommitDto[]>([]);
  const [loading, setLoading] = useState(true);
  const [banner, setBanner] = useState<{ code: string; message: string } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [selectedDatasetId, setSelectedDatasetId] = useState<string>("");
  const [selectedMetricId, setSelectedMetricId] = useState<string>("");
  const [selectedChartId, setSelectedChartId] = useState<string>("");
  const [selectedDashboardId, setSelectedDashboardId] = useState<string>("");
  const [chartToAddId, setChartToAddId] = useState<string>("");

  // Creation forms (minimal quick-create inputs)
  const [newDatasetName, setNewDatasetName] = useState("");
  const [newDatasetConnectorId, setNewDatasetConnectorId] = useState("");
  const [newDatasetSql, setNewDatasetSql] = useState("SELECT * FROM orders");

  const [newMetricName, setNewMetricName] = useState("");
  const [newMetricExpr, setNewMetricExpr] = useState("SUM(amount)");

  const [newChartName, setNewChartName] = useState("");
  const [newChartType, setNewChartType] = useState<ChartType>("bar");

  const [newDashboardTitle, setNewDashboardTitle] = useState("");

  // Live preview states
  const [datasetPreview, setDatasetPreview] = useState<DatasetPreviewResponse | null>(null);
  const [datasetPreviewBusy, setDatasetPreviewBusy] = useState(false);
  const [datasetPreviewError, setDatasetPreviewError] = useState<{
    code: string;
    message: string;
  } | null>(null);

  const [chartPreview, setChartPreview] = useState<QueryExecuteResponse | null>(null);
  const [chartPreviewBusy, setChartPreviewBusy] = useState(false);
  const [chartPreviewError, setChartPreviewError] = useState<{
    code: string;
    message: string;
  } | null>(null);

  // Filter creation form for active dashboard
  const [newFilterId, setNewFilterId] = useState("");
  const [newFilterColumn, setNewFilterColumn] = useState("");
  const [newFilterOp, setNewFilterOp] = useState<FilterOperator>("eq");
  const [newFilterDefault, setNewFilterDefault] = useState("");

  // Commit modal state
  const [commitModalOpen, setCommitModalOpen] = useState(false);
  const [commitBusy, setCommitBusy] = useState(false);
  const [commitError, setCommitError] = useState<{
    code: string;
    message: string;
    details?: unknown;
  } | null>(null);
  const [publishBusy, setPublishBusy] = useState(false);

  const draft = history.present;
  const committed = history.lastCommitted;
  const mutations = useMemo(
    () => computeMutations(committed, draft),
    [committed, draft],
  );
  const isDirty = mutations.length > 0;

  const datasetList = useMemo(
    () => Object.values(draft.datasets).sort((a, b) => a.id.localeCompare(b.id)),
    [draft.datasets],
  );
  const metricList = useMemo(
    () => Object.values(draft.metrics).sort((a, b) => a.id.localeCompare(b.id)),
    [draft.metrics],
  );
  const chartList = useMemo(
    () => Object.values(draft.charts).sort((a, b) => a.id.localeCompare(b.id)),
    [draft.charts],
  );
  const dashboardList = useMemo(
    () => Object.values(draft.dashboards).sort((a, b) => a.id.localeCompare(b.id)),
    [draft.dashboards],
  );

  const availableTargets = useMemo<AssetTarget[]>(() => {
    const out: AssetTarget[] = [];
    for (const d of Object.keys(committed.datasets).sort()) {
      out.push({ assetType: "dataset", assetId: d });
    }
    for (const m of Object.keys(committed.metrics).sort()) {
      out.push({ assetType: "metric", assetId: m });
    }
    for (const c of Object.keys(committed.charts).sort()) {
      out.push({ assetType: "chart", assetId: c });
    }
    for (const d of Object.keys(committed.dashboards).sort()) {
      out.push({ assetType: "dashboard", assetId: d });
    }
    return out;
  }, [committed]);

  const effectiveConnectorId =
    newDatasetConnectorId && connectors.some((c) => c.id === newDatasetConnectorId)
      ? newDatasetConnectorId
      : (connectors[0]?.id ?? "");

  const refreshWorkspace = useCallback(async () => {
    setLoading(true);
    setBanner(null);
    try {
      const [ws, historyRows] = await Promise.all([
        getWorkspace("head"),
        listCommits(50),
      ]);
      const snapshot = workspaceToDraft(ws);
      setHeadCommitId(ws.headCommitId ?? null);
      setCommits(historyRows);
      setHistory((prev) => markCommitted(prev, snapshot));

      setSelectedDatasetId((cur) =>
        cur && snapshot.datasets[cur] ? cur : (Object.keys(snapshot.datasets)[0] ?? ""),
      );
      setSelectedMetricId((cur) =>
        cur && snapshot.metrics[cur] ? cur : (Object.keys(snapshot.metrics)[0] ?? ""),
      );
      setSelectedChartId((cur) =>
        cur && snapshot.charts[cur] ? cur : (Object.keys(snapshot.charts)[0] ?? ""),
      );
      setSelectedDashboardId((cur) =>
        cur && snapshot.dashboards[cur] ? cur : (Object.keys(snapshot.dashboards)[0] ?? ""),
      );
    } catch (cause) {
      setBanner(toErrorInfo(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshWorkspace();
  }, [refreshWorkspace]);

  // Warn before closing tab with uncommitted BI edits (`OS-13`, `FR-16`).
  useEffect(() => {
    if (!isDirty) {
      return;
    }
    const handler = (event: BeforeUnloadEvent): void => {
      event.preventDefault();
    };
    window.addEventListener("beforeunload", handler);
    return () => window.removeEventListener("beforeunload", handler);
  }, [isDirty]);

  const pushDraft = useCallback(
    (updater: (current: WorkspaceDraft) => WorkspaceDraft, coalesceKey?: string) => {
      setNotice(null);
      setHistory((prev) => applyDraftMutation(prev, updater(prev.present), coalesceKey));
    },
    [],
  );

  const onUndo = useCallback(() => {
    setHistory((prev) => undoDraft(prev));
  }, []);

  const onRedo = useCallback(() => {
    setHistory((prev) => redoDraft(prev));
  }, []);

  // Keyboard shortcuts: Ctrl/Cmd+Z (undo), Ctrl/Cmd+Y or Ctrl/Cmd+Shift+Z (redo), Ctrl/Cmd+S (commit).
  useEffect(() => {
    if (!active) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent): void => {
      if (!(event.ctrlKey || event.metaKey)) {
        return;
      }
      const key = event.key.toLowerCase();
      if (key === "s") {
        event.preventDefault();
        setCommitError(null);
        setCommitModalOpen(true);
        return;
      }
      if (isTextEditableElement(event.target)) {
        return;
      }
      if (key === "z" && !event.shiftKey) {
        event.preventDefault();
        onUndo();
      } else if (key === "y" || (key === "z" && event.shiftKey)) {
        event.preventDefault();
        onRedo();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [active, onUndo, onRedo]);

  // Auto-select valid chartToAddId when chartList or active dashboard changes.
  const activeDataset = selectedDatasetId ? (draft.datasets[selectedDatasetId] ?? null) : null;
  const activeMetric = selectedMetricId ? (draft.metrics[selectedMetricId] ?? null) : null;
  const activeChart = selectedChartId ? (draft.charts[selectedChartId] ?? null) : null;
  const activeDashboard = selectedDashboardId
    ? (draft.dashboards[selectedDashboardId] ?? null)
    : null;

  const attachableCharts = useMemo(() => {
    if (!activeDashboard) {
      return chartList;
    }
    const attached = new Set(activeDashboard.definition.layout.map((l) => l.chartId));
    return chartList.filter((c) => !attached.has(c.id));
  }, [activeDashboard, chartList]);

  const effectiveChartToAddId =
    chartToAddId && attachableCharts.some((c) => c.id === chartToAddId)
      ? chartToAddId
      : (attachableCharts[0]?.id ?? "");

  async function onConfirmCommit(message: string): Promise<void> {
    if (mutations.length === 0) {
      return;
    }
    setCommitBusy(true);
    setCommitError(null);
    try {
      const created = await createCommit({
        parentCommitId: headCommitId,
        message,
        mutations,
      });
      setCommitModalOpen(false);
      setNotice(`Committed ${created.id.slice(0, 8)} ("${created.message}").`);
      await refreshWorkspace();
    } catch (cause) {
      setCommitError(toErrorInfo(cause));
    } finally {
      setCommitBusy(false);
    }
  }

  async function onTogglePublish(dashboardId: string, currentlyPublished: boolean): Promise<void> {
    setPublishBusy(true);
    setBanner(null);
    setNotice(null);
    try {
      if (currentlyPublished) {
        await unpublishDashboard(dashboardId);
        setNotice(`Unpublished dashboard "${dashboardId}".`);
      } else {
        const dto = await publishDashboard(dashboardId);
        setNotice(
          `Published dashboard "${dto.name}" pinned at commit ${(dto.publishedCommitId ?? "").slice(0, 8)}.`,
        );
      }
      await refreshWorkspace();
    } catch (cause) {
      setBanner(toErrorInfo(cause));
    } finally {
      setPublishBusy(false);
    }
  }

  async function onPreviewDataset(id: string): Promise<void> {
    setDatasetPreviewBusy(true);
    setDatasetPreviewError(null);
    try {
      const res = await previewDataset(id, { maxRows: 50 });
      setDatasetPreview(res);
    } catch (cause) {
      setDatasetPreview(null);
      setDatasetPreviewError(toErrorInfo(cause));
    } finally {
      setDatasetPreviewBusy(false);
    }
  }

  async function onPreviewChart(id: string): Promise<void> {
    setChartPreviewBusy(true);
    setChartPreviewError(null);
    try {
      const res = await getHeadChartData(id, { filters: [] });
      setChartPreview(res);
    } catch (cause) {
      setChartPreview(null);
      setChartPreviewError(toErrorInfo(cause));
    } finally {
      setChartPreviewBusy(false);
    }
  }

  // -------------------- Dataset actions --------------------
  function addDataset(): void {
    const name = newDatasetName.trim();
    if (!name || !effectiveConnectorId) {
      return;
    }
    const id = slugifyId("ds", name, draft.datasets);
    pushDraft((cur) => ({
      ...cur,
      datasets: {
        ...cur.datasets,
        [id]: {
          id,
          baseBlobHash: null,
          definition: {
            name,
            connectorId: effectiveConnectorId,
            sql: newDatasetSql.trim() || "SELECT 1",
          },
        },
      },
    }));
    setSelectedDatasetId(id);
    setNewDatasetName("");
  }

  function updateDataset(id: string, patch: Partial<DatasetDef>, coalesceKey?: string): void {
    pushDraft((cur) => {
      const entry = cur.datasets[id];
      if (!entry) {
        return cur;
      }
      return {
        ...cur,
        datasets: {
          ...cur.datasets,
          [id]: { ...entry, definition: { ...entry.definition, ...patch } },
        },
      };
    }, coalesceKey);
  }

  function deleteDataset(id: string): void {
    pushDraft((cur) => {
      const next = { ...cur.datasets };
      delete next[id];
      return { ...cur, datasets: next };
    });
    setSelectedDatasetId("");
  }

  // -------------------- Metric actions --------------------
  function addMetric(): void {
    const name = newMetricName.trim();
    const datasetId = selectedDatasetId || datasetList[0]?.id || "";
    if (!name || !datasetId) {
      return;
    }
    const id = slugifyId("metric", name, draft.metrics);
    pushDraft((cur) => ({
      ...cur,
      metrics: {
        ...cur.metrics,
        [id]: {
          id,
          baseBlobHash: null,
          definition: {
            name,
            datasetId,
            expression: newMetricExpr.trim() || "COUNT(*)",
          },
        },
      },
    }));
    setSelectedMetricId(id);
    setNewMetricName("");
  }

  function updateMetric(id: string, patch: Partial<MetricDef>, coalesceKey?: string): void {
    pushDraft((cur) => {
      const entry = cur.metrics[id];
      if (!entry) {
        return cur;
      }
      return {
        ...cur,
        metrics: {
          ...cur.metrics,
          [id]: { ...entry, definition: { ...entry.definition, ...patch } },
        },
      };
    }, coalesceKey);
  }

  function deleteMetric(id: string): void {
    pushDraft((cur) => {
      const next = { ...cur.metrics };
      delete next[id];
      return { ...cur, metrics: next };
    });
    setSelectedMetricId("");
  }

  // -------------------- Chart actions --------------------
  function addChart(): void {
    const name = newChartName.trim();
    const datasetId = selectedDatasetId || datasetList[0]?.id || "";
    if (!name || !datasetId) {
      return;
    }
    const id = slugifyId("chart", name, draft.charts);
    const defaultMetricIds = metricList
      .filter((m) => m.definition.datasetId === datasetId)
      .slice(0, 1)
      .map((m) => m.id);
    pushDraft((cur) => ({
      ...cur,
      charts: {
        ...cur.charts,
        [id]: {
          id,
          baseBlobHash: null,
          definition: {
            name,
            datasetId,
            chartType: newChartType,
            metricIds: defaultMetricIds,
            dimensionColumns: [],
          },
        },
      },
    }));
    setSelectedChartId(id);
    setNewChartName("");
  }

  function updateChart(id: string, patch: Partial<ChartDef>, coalesceKey?: string): void {
    pushDraft((cur) => {
      const entry = cur.charts[id];
      if (!entry) {
        return cur;
      }
      return {
        ...cur,
        charts: {
          ...cur.charts,
          [id]: { ...entry, definition: { ...entry.definition, ...patch } },
        },
      };
    }, coalesceKey);
  }

  function deleteChart(id: string): void {
    pushDraft((cur) => {
      const next = { ...cur.charts };
      delete next[id];
      return { ...cur, charts: next };
    });
    setSelectedChartId("");
  }

  // -------------------- Dashboard actions --------------------
  function addDashboard(): void {
    const title = newDashboardTitle.trim();
    if (!title) {
      return;
    }
    const id = slugifyId("dash", title, draft.dashboards);
    pushDraft((cur) => ({
      ...cur,
      dashboards: {
        ...cur.dashboards,
        [id]: {
          id,
          baseBlobHash: null,
          publishedCommitId: null,
          definition: {
            title,
            layout: [],
            filters: [],
          },
        },
      },
    }));
    setSelectedDashboardId(id);
    setNewDashboardTitle("");
  }

  function updateDashboard(
    id: string,
    patch: Partial<DashboardDef>,
    coalesceKey?: string,
  ): void {
    pushDraft((cur) => {
      const entry = cur.dashboards[id];
      if (!entry) {
        return cur;
      }
      return {
        ...cur,
        dashboards: {
          ...cur.dashboards,
          [id]: { ...entry, definition: { ...entry.definition, ...patch } },
        },
      };
    }, coalesceKey);
  }

  function deleteDashboard(id: string): void {
    pushDraft((cur) => {
      const next = { ...cur.dashboards };
      delete next[id];
      return { ...cur, dashboards: next };
    });
    setSelectedDashboardId("");
  }

  function attachChartToDashboard(dashboardId: string, chartId: string): void {
    if (!chartId) {
      return;
    }
    pushDraft((cur) => {
      const entry = cur.dashboards[dashboardId];
      if (!entry) {
        return cur;
      }
      if (entry.definition.layout.some((l) => l.chartId === chartId)) {
        return cur;
      }
      const nextY = entry.definition.layout.reduce(
        (maxY, item) => Math.max(maxY, item.y + item.h),
        0,
      );
      return {
        ...cur,
        dashboards: {
          ...cur.dashboards,
          [dashboardId]: {
            ...entry,
            definition: {
              ...entry.definition,
              layout: [
                ...entry.definition.layout,
                { chartId, x: 0, y: nextY, w: 6, h: 4 },
              ],
            },
          },
        },
      };
    });
  }

  function updateLayoutItem(
    dashboardId: string,
    chartId: string,
    patch: { x?: number; y?: number; w?: number; h?: number },
  ): void {
    // Coalesce rapid typing/stepper bursts on the same field into one undo step (`FR-16`).
    const field = Object.keys(patch).sort().join(",");
    pushDraft((cur) => {
      const entry = cur.dashboards[dashboardId];
      if (!entry) {
        return cur;
      }
      const layout = entry.definition.layout.map((item) => {
        if (item.chartId !== chartId) {
          return item;
        }
        return {
          chartId: item.chartId,
          x: Math.max(0, Math.min(11, Math.round(patch.x ?? item.x))),
          y: Math.max(0, Math.round(patch.y ?? item.y)),
          w: Math.max(1, Math.min(12, Math.round(patch.w ?? item.w))),
          h: Math.max(1, Math.min(20, Math.round(patch.h ?? item.h))),
        };
      });
      return {
        ...cur,
        dashboards: {
          ...cur.dashboards,
          [dashboardId]: {
            ...entry,
            definition: { ...entry.definition, layout },
          },
        },
      };
    }, `layout:${dashboardId}:${chartId}:${field}`);
  }

  function removeChartFromDashboard(dashboardId: string, chartId: string): void {
    pushDraft((cur) => {
      const entry = cur.dashboards[dashboardId];
      if (!entry) {
        return cur;
      }
      return {
        ...cur,
        dashboards: {
          ...cur.dashboards,
          [dashboardId]: {
            ...entry,
            definition: {
              ...entry.definition,
              layout: entry.definition.layout.filter((l) => l.chartId !== chartId),
            },
          },
        },
      };
    });
  }

  function addFilterToDashboard(dashboardId: string): void {
    const id = newFilterId.trim();
    const column = newFilterColumn.trim();
    if (!id || !column) {
      return;
    }
    const filter: DashboardFilterDef = {
      id,
      column,
      operator: newFilterOp,
      defaultValue: newFilterDefault.trim() ? newFilterDefault.trim() : undefined,
    };
    pushDraft((cur) => {
      const entry = cur.dashboards[dashboardId];
      if (!entry) {
        return cur;
      }
      if (entry.definition.filters.some((f) => f.id === id)) {
        return cur;
      }
      return {
        ...cur,
        dashboards: {
          ...cur.dashboards,
          [dashboardId]: {
            ...entry,
            definition: {
              ...entry.definition,
              filters: [...entry.definition.filters, filter],
            },
          },
        },
      };
    });
    setNewFilterId("");
    setNewFilterColumn("");
    setNewFilterDefault("");
  }

  function removeFilterFromDashboard(dashboardId: string, filterId: string): void {
    pushDraft((cur) => {
      const entry = cur.dashboards[dashboardId];
      if (!entry) {
        return cur;
      }
      return {
        ...cur,
        dashboards: {
          ...cur.dashboards,
          [dashboardId]: {
            ...entry,
            definition: {
              ...entry.definition,
              filters: entry.definition.filters.filter((f) => f.id !== filterId),
            },
          },
        },
      };
    });
  }

  const fieldClass =
    "rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-sm text-slate-900 outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200";

  return (
    <section
      aria-label="BI Studio"
      className="flex flex-col gap-4 rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
    >
      {/* Studio Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-200 pb-3">
        <div className="flex flex-wrap items-center gap-2">
          <h2 className="mr-2 text-base font-semibold text-slate-900">BI Studio</h2>
          <span
            data-testid="head-commit-badge"
            className="rounded-full bg-slate-100 px-2.5 py-0.5 font-mono text-[11px] font-medium text-slate-700"
          >
            HEAD · {headCommitId ? headCommitId.slice(0, 8) : "uncommitted"}
          </span>
          <span
            data-testid="commit-count-badge"
            className="rounded-full bg-indigo-50 px-2.5 py-0.5 text-[11px] font-medium text-indigo-700"
          >
            {commits.length} commit{commits.length === 1 ? "" : "s"}
          </span>
          {isDirty && (
            <span
              data-testid="dirty-badge"
              className="rounded-full bg-amber-100 px-2.5 py-0.5 text-[11px] font-semibold text-amber-800"
            >
              {mutations.length} uncommitted change{mutations.length === 1 ? "" : "s"}
            </span>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            disabled={history.past.length === 0}
            onClick={onUndo}
            title="Undo (Ctrl+Z)"
            className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-40"
          >
            Undo ({history.past.length})
          </button>
          <button
            type="button"
            disabled={history.future.length === 0}
            onClick={onRedo}
            title="Redo (Ctrl+Y)"
            className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-40"
          >
            Redo ({history.future.length})
          </button>
          {isDirty && (
            <button
              type="button"
              onClick={() => setHistory((prev) => discardDrafts(prev))}
              className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-50"
            >
              Discard drafts
            </button>
          )}
          <button
            type="button"
            disabled={!isDirty}
            onClick={() => {
              setCommitError(null);
              setCommitModalOpen(true);
            }}
            title="Commit changes (Ctrl+S)"
            className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-40"
          >
            Commit changes…
          </button>
        </div>
      </div>

      {/* Sub-navigation */}
      <nav aria-label="BI Studio sections" className="flex flex-wrap items-center gap-2">
        {(
          [
            ["dashboards", `Dashboards (${dashboardList.length})`],
            ["charts", `Charts (${chartList.length})`],
            ["metrics", `Metrics (${metricList.length})`],
            ["datasets", `Datasets (${datasetList.length})`],
            ["vcs", "History & VCS"],
          ] as Array<[StudioTab, string]>
        ).map(([tabId, label]) => (
          <button
            key={tabId}
            type="button"
            onClick={() => setSubTab(tabId)}
            className={`rounded-md px-3 py-1.5 text-xs font-medium transition ${
              subTab === tabId
                ? "bg-slate-900 text-white"
                : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
            }`}
          >
            {label}
          </button>
        ))}
      </nav>

      {banner && (
        <div
          role="alert"
          className="rounded-md border border-red-200 bg-red-50 px-3.5 py-2.5 text-sm text-red-800"
        >
          <span className="mr-2 rounded bg-red-100 px-1.5 py-0.5 font-mono text-xs font-semibold text-red-900">
            {banner.code}
          </span>
          <span>{banner.message}</span>
        </div>
      )}

      {notice && (
        <p
          role="status"
          className="rounded-md border border-emerald-200 bg-emerald-50 px-3.5 py-2 text-xs font-medium text-emerald-800"
        >
          {notice}
        </p>
      )}

      {loading ? (
        <p className="py-8 text-center text-sm text-slate-500">Loading BI workspace…</p>
      ) : (
        <>
          {/* ======================== DATASETS TAB ======================== */}
          {subTab === "datasets" && (
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <div className="flex flex-col gap-3 lg:col-span-4">
                <div className="rounded-md border border-slate-200 bg-slate-50 p-3">
                  <h3 className="mb-2 text-xs font-semibold uppercase tracking-wide text-slate-600">
                    New dataset
                  </h3>
                  <div className="flex flex-col gap-2">
                    <input
                      aria-label="New dataset name"
                      type="text"
                      placeholder="Dataset name (e.g. Orders)"
                      value={newDatasetName}
                      onChange={(e) => setNewDatasetName(e.target.value)}
                      className={fieldClass}
                    />
                    <select
                      aria-label="New dataset connector"
                      value={effectiveConnectorId}
                      onChange={(e) => setNewDatasetConnectorId(e.target.value)}
                      className={fieldClass}
                    >
                      {connectors.length === 0 ? (
                        <option value="">No connectors available</option>
                      ) : (
                        connectors.map((c) => (
                          <option key={c.id} value={c.id}>
                            {c.name} ({c.type})
                          </option>
                        ))
                      )}
                    </select>
                    <textarea
                      aria-label="New dataset SQL"
                      rows={3}
                      value={newDatasetSql}
                      onChange={(e) => setNewDatasetSql(e.target.value)}
                      spellCheck={false}
                      className="rounded-md border border-slate-300 bg-slate-950 p-2 font-mono text-xs text-slate-100"
                    />
                    <button
                      type="button"
                      disabled={!newDatasetName.trim() || !effectiveConnectorId}
                      onClick={addDataset}
                      className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-50"
                    >
                      Add dataset
                    </button>
                  </div>
                </div>

                <div className="flex flex-col gap-1.5">
                  {datasetList.map((ds) => (
                    <button
                      key={ds.id}
                      type="button"
                      onClick={() => {
                        setSelectedDatasetId(ds.id);
                        setDatasetPreview(null);
                        setDatasetPreviewError(null);
                      }}
                      className={`flex items-center justify-between rounded-md border px-3 py-2 text-left text-xs transition ${
                        activeDataset?.id === ds.id
                          ? "border-indigo-500 bg-indigo-50 text-indigo-900"
                          : "border-slate-200 bg-white text-slate-800 hover:bg-slate-50"
                      }`}
                    >
                      <span className="truncate font-medium">{ds.definition.name}</span>
                      <span className="font-mono text-[10px] text-slate-500">{ds.id}</span>
                    </button>
                  ))}
                </div>
              </div>

              <div className="flex flex-col gap-3 lg:col-span-8">
                {!activeDataset ? (
                  <p className="rounded-md border border-dashed border-slate-200 bg-slate-50 p-6 text-center text-xs text-slate-500">
                    Select or create a dataset.
                  </p>
                ) : (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="font-mono text-xs text-slate-500">
                        dataset:{activeDataset.id}
                      </span>
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          disabled={datasetPreviewBusy || !committed.datasets[activeDataset.id]}
                          onClick={() => {
                            void onPreviewDataset(activeDataset.id);
                          }}
                          className="rounded-md bg-emerald-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-emerald-700 disabled:opacity-50"
                        >
                          {datasetPreviewBusy ? "Previewing…" : "Preview SQL"}
                        </button>
                        <button
                          type="button"
                          onClick={() => deleteDataset(activeDataset.id)}
                          className="rounded-md border border-red-300 bg-white px-3 py-1.5 text-xs font-medium text-red-700 hover:bg-red-50"
                        >
                          Delete dataset
                        </button>
                      </div>
                    </div>

                    {((activeDataset.warnings && activeDataset.warnings.length > 0) ||
                      (datasetPreview && datasetPreview.warnings.length > 0)) && (
                      <div
                        role="note"
                        className="rounded-md border border-amber-300 bg-amber-50 px-3 py-2 text-xs text-amber-900"
                      >
                        <strong className="font-semibold">
                          ClickHouse ReplacingMergeTree warning (FR-11):
                        </strong>
                        <ul className="mt-1 list-disc pl-4">
                          {(datasetPreview?.warnings ?? activeDataset.warnings ?? []).map(
                            (w, idx) => (
                              <li key={idx}>{w}</li>
                            ),
                          )}
                        </ul>
                      </div>
                    )}

                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Dataset name
                        <input
                          type="text"
                          value={activeDataset.definition.name}
                          onChange={(e) =>
                            updateDataset(
                              activeDataset.id,
                              { name: e.target.value },
                              `ds:${activeDataset.id}:name`,
                            )
                          }
                          className={fieldClass}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Connector
                        <select
                          value={activeDataset.definition.connectorId}
                          onChange={(e) =>
                            updateDataset(activeDataset.id, { connectorId: e.target.value })
                          }
                          className={fieldClass}
                        >
                          {connectors.map((c) => (
                            <option key={c.id} value={c.id}>
                              {c.name} ({c.type})
                            </option>
                          ))}
                        </select>
                      </label>
                    </div>

                    <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                      SQL query
                      <textarea
                        rows={5}
                        spellCheck={false}
                        value={activeDataset.definition.sql}
                        onChange={(e) =>
                          updateDataset(
                            activeDataset.id,
                            { sql: e.target.value },
                            `ds:${activeDataset.id}:sql`,
                          )
                        }
                        className="rounded-md border border-slate-300 bg-slate-950 p-3 font-mono text-xs text-slate-100"
                      />
                    </label>
                    <p className="text-[11px] text-slate-500">
                      ClickHouse note: unaliased{" "}
                      <code className="rounded bg-slate-100 px-1 font-mono">
                        FROM raw_orders FINAL
                      </code>{" "}
                      is supported; aliased{" "}
                      <code className="rounded bg-slate-100 px-1 font-mono">
                        FROM raw_orders AS o FINAL
                      </code>{" "}
                      is currently rejected by <code className="font-mono">sqlparser 0.63.0</code>.
                      Commit new or edited datasets before running Preview SQL.
                    </p>

                    {datasetPreviewError && (
                      <div
                        role="alert"
                        className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-800"
                      >
                        <span className="mr-1.5 rounded bg-red-100 px-1 py-0.5 font-mono font-semibold text-red-900">
                          {datasetPreviewError.code}
                        </span>
                        <span>{datasetPreviewError.message}</span>
                      </div>
                    )}

                    {datasetPreview && (
                      <div className="max-h-64 overflow-auto rounded-md border border-slate-200">
                        <table className="w-full border-collapse text-left text-xs">
                          <thead className="sticky top-0 bg-slate-50">
                            <tr className="border-b border-slate-200">
                              {datasetPreview.columns.map((col, idx) => (
                                <th key={`${col.name}-${idx}`} className="px-3 py-2 font-semibold">
                                  {col.name}
                                </th>
                              ))}
                            </tr>
                          </thead>
                          <tbody>
                            {datasetPreview.rows.map((row, rIdx) => (
                              <tr key={rIdx} className="border-b border-slate-100 last:border-0">
                                {row.map((cell, cIdx) => (
                                  <td
                                    key={cIdx}
                                    className="whitespace-nowrap px-3 py-1.5 font-mono text-slate-800"
                                  >
                                    {formatCell(cell)}
                                  </td>
                                ))}
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </div>
                    )}
                  </>
                )}
              </div>
            </div>
          )}

          {/* ======================== METRICS TAB ======================== */}
          {subTab === "metrics" && (
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <div className="flex flex-col gap-3 lg:col-span-4">
                <div className="rounded-md border border-slate-200 bg-slate-50 p-3">
                  <h3 className="mb-2 text-xs font-semibold uppercase tracking-wide text-slate-600">
                    New metric
                  </h3>
                  <div className="flex flex-col gap-2">
                    <input
                      aria-label="New metric name"
                      type="text"
                      placeholder="Metric name (e.g. GMV)"
                      value={newMetricName}
                      onChange={(e) => setNewMetricName(e.target.value)}
                      className={fieldClass}
                    />
                    <input
                      aria-label="New metric expression"
                      type="text"
                      placeholder="SUM(amount)"
                      value={newMetricExpr}
                      onChange={(e) => setNewMetricExpr(e.target.value)}
                      className={`${fieldClass} font-mono`}
                    />
                    <button
                      type="button"
                      disabled={!newMetricName.trim() || datasetList.length === 0}
                      onClick={addMetric}
                      className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-50"
                    >
                      Add metric
                    </button>
                  </div>
                </div>

                <div className="flex flex-col gap-1.5">
                  {metricList.map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      onClick={() => setSelectedMetricId(m.id)}
                      className={`flex items-center justify-between rounded-md border px-3 py-2 text-left text-xs transition ${
                        activeMetric?.id === m.id
                          ? "border-indigo-500 bg-indigo-50 text-indigo-900"
                          : "border-slate-200 bg-white text-slate-800 hover:bg-slate-50"
                      }`}
                    >
                      <span className="truncate font-medium">{m.definition.name}</span>
                      <span className="font-mono text-[10px] text-slate-500">{m.id}</span>
                    </button>
                  ))}
                </div>
              </div>

              <div className="flex flex-col gap-3 lg:col-span-8">
                {!activeMetric ? (
                  <p className="rounded-md border border-dashed border-slate-200 bg-slate-50 p-6 text-center text-xs text-slate-500">
                    Select or create a metric.
                  </p>
                ) : (
                  <>
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-mono text-xs text-slate-500">
                        metric:{activeMetric.id}
                      </span>
                      <button
                        type="button"
                        onClick={() => deleteMetric(activeMetric.id)}
                        className="rounded-md border border-red-300 bg-white px-3 py-1.5 text-xs font-medium text-red-700 hover:bg-red-50"
                      >
                        Delete metric
                      </button>
                    </div>
                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Metric name
                        <input
                          type="text"
                          value={activeMetric.definition.name}
                          onChange={(e) =>
                            updateMetric(
                              activeMetric.id,
                              { name: e.target.value },
                              `metric:${activeMetric.id}:name`,
                            )
                          }
                          className={fieldClass}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Dataset
                        <select
                          value={activeMetric.definition.datasetId}
                          onChange={(e) =>
                            updateMetric(activeMetric.id, { datasetId: e.target.value })
                          }
                          className={fieldClass}
                        >
                          {datasetList.map((d) => (
                            <option key={d.id} value={d.id}>
                              {d.definition.name} ({d.id})
                            </option>
                          ))}
                        </select>
                      </label>
                    </div>
                    <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                      Aggregate expression
                      <input
                        type="text"
                        value={activeMetric.definition.expression}
                        onChange={(e) =>
                          updateMetric(
                            activeMetric.id,
                            { expression: e.target.value },
                            `metric:${activeMetric.id}:expr`,
                          )
                        }
                        className={`${fieldClass} font-mono`}
                      />
                    </label>
                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Filter SQL (optional)
                        <input
                          type="text"
                          placeholder="status = 'paid'"
                          value={activeMetric.definition.filterSql ?? ""}
                          onChange={(e) =>
                            updateMetric(
                              activeMetric.id,
                              {
                                filterSql: e.target.value.trim()
                                  ? e.target.value
                                  : undefined,
                              },
                              `metric:${activeMetric.id}:filter`,
                            )
                          }
                          className={`${fieldClass} font-mono`}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Default time grain
                        <select
                          value={activeMetric.definition.defaultTimeGrain ?? ""}
                          onChange={(e) =>
                            updateMetric(activeMetric.id, {
                              defaultTimeGrain: e.target.value
                                ? (e.target.value as TimeGrain)
                                : undefined,
                            })
                          }
                          className={fieldClass}
                        >
                          <option value="">None</option>
                          {TIME_GRAINS.map((g) => (
                            <option key={g} value={g}>
                              {g}
                            </option>
                          ))}
                        </select>
                      </label>
                    </div>
                  </>
                )}
              </div>
            </div>
          )}

          {/* ======================== CHARTS TAB ======================== */}
          {subTab === "charts" && (
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <div className="flex flex-col gap-3 lg:col-span-4">
                <div className="rounded-md border border-slate-200 bg-slate-50 p-3">
                  <h3 className="mb-2 text-xs font-semibold uppercase tracking-wide text-slate-600">
                    New chart
                  </h3>
                  <div className="flex flex-col gap-2">
                    <input
                      aria-label="New chart name"
                      type="text"
                      placeholder="Chart name (e.g. Chart A)"
                      value={newChartName}
                      onChange={(e) => setNewChartName(e.target.value)}
                      className={fieldClass}
                    />
                    <select
                      aria-label="New chart type"
                      value={newChartType}
                      onChange={(e) => setNewChartType(e.target.value as ChartType)}
                      className={fieldClass}
                    >
                      {CHART_TYPES.map((t) => (
                        <option key={t} value={t}>
                          {t}
                        </option>
                      ))}
                    </select>
                    <button
                      type="button"
                      disabled={!newChartName.trim() || datasetList.length === 0}
                      onClick={addChart}
                      className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-50"
                    >
                      Add chart
                    </button>
                  </div>
                </div>

                <div className="flex flex-col gap-1.5">
                  {chartList.map((c) => (
                    <button
                      key={c.id}
                      type="button"
                      onClick={() => {
                        setSelectedChartId(c.id);
                        setChartPreview(null);
                        setChartPreviewError(null);
                      }}
                      className={`flex items-center justify-between rounded-md border px-3 py-2 text-left text-xs transition ${
                        activeChart?.id === c.id
                          ? "border-indigo-500 bg-indigo-50 text-indigo-900"
                          : "border-slate-200 bg-white text-slate-800 hover:bg-slate-50"
                      }`}
                    >
                      <span className="truncate font-medium">{c.definition.name}</span>
                      <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] uppercase text-slate-600">
                        {c.definition.chartType}
                      </span>
                    </button>
                  ))}
                </div>
              </div>

              <div className="flex flex-col gap-3 lg:col-span-8">
                {!activeChart ? (
                  <p className="rounded-md border border-dashed border-slate-200 bg-slate-50 p-6 text-center text-xs text-slate-500">
                    Select or create a chart.
                  </p>
                ) : (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="font-mono text-xs text-slate-500">
                        chart:{activeChart.id}
                      </span>
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          disabled={chartPreviewBusy || !committed.charts[activeChart.id]}
                          onClick={() => {
                            void onPreviewChart(activeChart.id);
                          }}
                          className="rounded-md bg-emerald-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-emerald-700 disabled:opacity-50"
                        >
                          {chartPreviewBusy ? "Loading…" : "Preview chart"}
                        </button>
                        <button
                          type="button"
                          onClick={() => deleteChart(activeChart.id)}
                          className="rounded-md border border-red-300 bg-white px-3 py-1.5 text-xs font-medium text-red-700 hover:bg-red-50"
                        >
                          Delete chart
                        </button>
                      </div>
                    </div>

                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Chart name
                        <input
                          type="text"
                          value={activeChart.definition.name}
                          onChange={(e) =>
                            updateChart(
                              activeChart.id,
                              { name: e.target.value },
                              `chart:${activeChart.id}:name`,
                            )
                          }
                          className={fieldClass}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Chart type
                        <select
                          value={activeChart.definition.chartType}
                          onChange={(e) =>
                            updateChart(activeChart.id, {
                              chartType: e.target.value as ChartType,
                            })
                          }
                          className={fieldClass}
                        >
                          {CHART_TYPES.map((t) => (
                            <option key={t} value={t}>
                              {t}
                            </option>
                          ))}
                        </select>
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Dataset
                        <select
                          value={activeChart.definition.datasetId}
                          onChange={(e) =>
                            updateChart(activeChart.id, { datasetId: e.target.value })
                          }
                          className={fieldClass}
                        >
                          {datasetList.map((d) => (
                            <option key={d.id} value={d.id}>
                              {d.definition.name}
                            </option>
                          ))}
                        </select>
                      </label>
                    </div>

                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Dimensions (comma-separated)
                        <input
                          type="text"
                          placeholder="city"
                          value={activeChart.definition.dimensionColumns.join(", ")}
                          onChange={(e) => {
                            const dims = e.target.value
                              .split(",")
                              .map((s) => s.trim())
                              .filter((s) => s.length > 0);
                            updateChart(
                              activeChart.id,
                              { dimensionColumns: dims },
                              `chart:${activeChart.id}:dims`,
                            );
                          }}
                          className={`${fieldClass} font-mono`}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Time column (optional)
                        <input
                          type="text"
                          placeholder="order_date"
                          value={activeChart.definition.timeColumn ?? ""}
                          onChange={(e) =>
                            updateChart(
                              activeChart.id,
                              {
                                timeColumn: e.target.value.trim()
                                  ? e.target.value.trim()
                                  : undefined,
                              },
                              `chart:${activeChart.id}:timeCol`,
                            )
                          }
                          className={`${fieldClass} font-mono`}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Time grain
                        <select
                          value={activeChart.definition.timeGrain ?? ""}
                          onChange={(e) =>
                            updateChart(activeChart.id, {
                              timeGrain: e.target.value
                                ? (e.target.value as TimeGrain)
                                : undefined,
                            })
                          }
                          className={fieldClass}
                        >
                          <option value="">None</option>
                          {TIME_GRAINS.map((g) => (
                            <option key={g} value={g}>
                              {g}
                            </option>
                          ))}
                        </select>
                      </label>
                    </div>

                    <div className="flex flex-col gap-1.5">
                      <span className="text-xs font-medium text-slate-700">Metrics</span>
                      <div className="flex flex-wrap gap-2">
                        {metricList
                          .filter((m) => m.definition.datasetId === activeChart.definition.datasetId)
                          .map((m) => {
                            const checked = activeChart.definition.metricIds.includes(m.id);
                            return (
                              <label
                                key={m.id}
                                className={`inline-flex cursor-pointer items-center gap-1.5 rounded border px-2 py-1 text-xs ${
                                  checked
                                    ? "border-indigo-400 bg-indigo-50 text-indigo-800"
                                    : "border-slate-200 bg-slate-50 text-slate-700"
                                }`}
                              >
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  onChange={() => {
                                    const nextIds = checked
                                      ? activeChart.definition.metricIds.filter(
                                          (id) => id !== m.id,
                                        )
                                      : [...activeChart.definition.metricIds, m.id];
                                    updateChart(activeChart.id, { metricIds: nextIds });
                                  }}
                                />
                                <span>{m.definition.name}</span>
                              </label>
                            );
                          })}
                      </div>
                    </div>

                    <EChartCard
                      chartType={activeChart.definition.chartType}
                      data={chartPreview}
                      loading={chartPreviewBusy}
                      error={chartPreviewError}
                      echartsOptions={activeChart.definition.echartsOptions}
                      height={220}
                    />
                  </>
                )}
              </div>
            </div>
          )}

          {/* ======================== DASHBOARDS TAB ======================== */}
          {subTab === "dashboards" && (
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
              <div className="flex flex-col gap-3 lg:col-span-3">
                <div className="rounded-md border border-slate-200 bg-slate-50 p-3">
                  <h3 className="mb-2 text-xs font-semibold uppercase tracking-wide text-slate-600">
                    New dashboard
                  </h3>
                  <div className="flex flex-col gap-2">
                    <input
                      aria-label="New dashboard title"
                      type="text"
                      placeholder="Dashboard title"
                      value={newDashboardTitle}
                      onChange={(e) => setNewDashboardTitle(e.target.value)}
                      className={fieldClass}
                    />
                    <button
                      type="button"
                      disabled={!newDashboardTitle.trim()}
                      onClick={addDashboard}
                      className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-50"
                    >
                      Add dashboard
                    </button>
                  </div>
                </div>

                <div className="flex flex-col gap-1.5">
                  {dashboardList.map((d) => (
                    <button
                      key={d.id}
                      type="button"
                      onClick={() => setSelectedDashboardId(d.id)}
                      className={`flex items-center justify-between gap-2 rounded-md border px-3 py-2 text-left text-xs transition ${
                        activeDashboard?.id === d.id
                          ? "border-indigo-500 bg-indigo-50 text-indigo-900"
                          : "border-slate-200 bg-white text-slate-800 hover:bg-slate-50"
                      }`}
                    >
                      <span className="truncate font-medium">{d.definition.title}</span>
                      {d.publishedCommitId && (
                        <span className="shrink-0 rounded bg-emerald-100 px-1.5 py-0.5 text-[10px] font-semibold text-emerald-800">
                          live
                        </span>
                      )}
                    </button>
                  ))}
                </div>
              </div>

              <div className="flex flex-col gap-4 lg:col-span-9">
                {!activeDashboard ? (
                  <p className="rounded-md border border-dashed border-slate-200 bg-slate-50 p-6 text-center text-xs text-slate-500">
                    Select or create a dashboard to compose charts and publish snapshots.
                  </p>
                ) : (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono text-xs text-slate-500">
                          dashboard:{activeDashboard.id}
                        </span>
                        {activeDashboard.publishedCommitId ? (
                          <span className="rounded-full bg-emerald-100 px-2 py-0.5 font-mono text-[10px] font-semibold text-emerald-800">
                            Published · {activeDashboard.publishedCommitId.slice(0, 8)}
                          </span>
                        ) : (
                          <span className="rounded-full bg-slate-100 px-2 py-0.5 text-[10px] font-medium text-slate-600">
                            Draft only
                          </span>
                        )}
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <button
                          type="button"
                          disabled={
                            publishBusy || isDirty || !committed.dashboards[activeDashboard.id]
                          }
                          title={
                            isDirty
                              ? "Commit or discard drafts first: publishing pins HEAD and reloads the workspace."
                              : undefined
                          }
                          onClick={() => {
                            void onTogglePublish(activeDashboard.id, false);
                          }}
                          className="rounded-md bg-emerald-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-emerald-700 disabled:opacity-50"
                        >
                          Publish
                        </button>
                        {activeDashboard.publishedCommitId && (
                          <button
                            type="button"
                            disabled={publishBusy || isDirty}
                            title={
                              isDirty
                                ? "Commit or discard drafts first: unpublishing reloads the workspace."
                                : undefined
                            }
                            onClick={() => {
                              void onTogglePublish(activeDashboard.id, true);
                            }}
                            className="rounded-md border border-amber-300 bg-amber-50 px-3 py-1.5 text-xs font-semibold text-amber-900 hover:bg-amber-100 disabled:opacity-50"
                          >
                            Unpublish
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => deleteDashboard(activeDashboard.id)}
                          className="rounded-md border border-red-300 bg-white px-3 py-1.5 text-xs font-medium text-red-700 hover:bg-red-50"
                        >
                          Delete dashboard
                        </button>
                      </div>
                    </div>

                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Dashboard title
                        <input
                          type="text"
                          aria-label="Dashboard title"
                          value={activeDashboard.definition.title}
                          onChange={(e) =>
                            updateDashboard(
                              activeDashboard.id,
                              { title: e.target.value },
                              `dash:${activeDashboard.id}:title`,
                            )
                          }
                          className={fieldClass}
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                        Description (optional)
                        <input
                          type="text"
                          value={activeDashboard.definition.description ?? ""}
                          onChange={(e) =>
                            updateDashboard(
                              activeDashboard.id,
                              {
                                description: e.target.value.trim()
                                  ? e.target.value
                                  : undefined,
                              },
                              `dash:${activeDashboard.id}:desc`,
                            )
                          }
                          className={fieldClass}
                        />
                      </label>
                    </div>

                    {/* Attach chart control */}
                    <div className="flex flex-wrap items-end gap-2 rounded-md border border-slate-200 bg-slate-50 p-3">
                      <label className="flex min-w-52 flex-1 flex-col gap-1 text-xs font-medium text-slate-700">
                        Add chart to layout
                        <select
                          aria-label="Chart to add"
                          value={effectiveChartToAddId}
                          onChange={(e) => setChartToAddId(e.target.value)}
                          className={fieldClass}
                        >
                          {attachableCharts.length === 0 ? (
                            <option value="">All charts attached</option>
                          ) : (
                            attachableCharts.map((c) => (
                              <option key={c.id} value={c.id}>
                                {c.definition.name} ({c.definition.chartType})
                              </option>
                            ))
                          )}
                        </select>
                      </label>
                      <button
                        type="button"
                        disabled={!effectiveChartToAddId}
                        onClick={() =>
                          attachChartToDashboard(activeDashboard.id, effectiveChartToAddId)
                        }
                        className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-50"
                      >
                        Add to layout
                      </button>
                    </div>

                    {/* Grid layout widgets */}
                    {activeDashboard.definition.layout.length === 0 ? (
                      <p className="rounded-md border border-dashed border-slate-200 bg-slate-50 p-5 text-center text-xs text-slate-500">
                        No charts attached to this dashboard yet.
                      </p>
                    ) : (
                      <div className="grid grid-cols-1 gap-3 md:grid-cols-12">
                        {[...activeDashboard.definition.layout]
                          .sort((a, b) => (a.y !== b.y ? a.y - b.y : a.x - b.x))
                          .map((item) => {
                            const chart = draft.charts[item.chartId];
                            return (
                              <div
                                key={item.chartId}
                                data-testid={`studio-widget-${item.chartId}`}
                                className={`flex min-w-0 flex-col gap-2 rounded-lg border border-slate-200 bg-slate-50 p-3 ${colSpanClass(item.w)}`}
                              >
                                <div className="flex items-start justify-between gap-2">
                                  <div className="min-w-0">
                                    <p className="truncate text-sm font-semibold text-slate-900">
                                      {chart?.definition.name ?? item.chartId}
                                    </p>
                                    <p className="font-mono text-[10px] text-slate-500">
                                      {item.chartId} · x={item.x} y={item.y} w={item.w} h={item.h}
                                    </p>
                                  </div>
                                  <button
                                    type="button"
                                    aria-label={`Remove ${chart?.definition.name ?? item.chartId}`}
                                    onClick={() =>
                                      removeChartFromDashboard(
                                        activeDashboard.id,
                                        item.chartId,
                                      )
                                    }
                                    className="rounded border border-red-200 bg-white px-2 py-0.5 text-[11px] font-medium text-red-700 hover:bg-red-50"
                                  >
                                    Remove
                                  </button>
                                </div>
                                <div className="grid grid-cols-4 gap-2">
                                  <label className="flex flex-col gap-0.5 text-[10px] font-medium text-slate-600">
                                    X
                                    <input
                                      type="number"
                                      min={0}
                                      max={11}
                                      aria-label={`${chart?.definition.name ?? item.chartId} X`}
                                      value={item.x}
                                      onChange={(e) => {
                                        const v = Number.parseInt(e.target.value, 10);
                                        if (Number.isFinite(v)) {
                                          updateLayoutItem(activeDashboard.id, item.chartId, {
                                            x: v,
                                          });
                                        }
                                      }}
                                      className="rounded border border-slate-300 bg-white px-1.5 py-1 text-xs"
                                    />
                                  </label>
                                  <label className="flex flex-col gap-0.5 text-[10px] font-medium text-slate-600">
                                    Y
                                    <input
                                      type="number"
                                      min={0}
                                      aria-label={`${chart?.definition.name ?? item.chartId} Y`}
                                      value={item.y}
                                      onChange={(e) => {
                                        const v = Number.parseInt(e.target.value, 10);
                                        if (Number.isFinite(v)) {
                                          updateLayoutItem(activeDashboard.id, item.chartId, {
                                            y: v,
                                          });
                                        }
                                      }}
                                      className="rounded border border-slate-300 bg-white px-1.5 py-1 text-xs"
                                    />
                                  </label>
                                  <label className="flex flex-col gap-0.5 text-[10px] font-medium text-slate-600">
                                    Width
                                    <input
                                      type="number"
                                      min={1}
                                      max={12}
                                      aria-label={`${chart?.definition.name ?? item.chartId} width`}
                                      value={item.w}
                                      onChange={(e) => {
                                        const v = Number.parseInt(e.target.value, 10);
                                        if (Number.isFinite(v)) {
                                          updateLayoutItem(activeDashboard.id, item.chartId, {
                                            w: v,
                                          });
                                        }
                                      }}
                                      className="rounded border border-slate-300 bg-white px-1.5 py-1 text-xs"
                                    />
                                  </label>
                                  <label className="flex flex-col gap-0.5 text-[10px] font-medium text-slate-600">
                                    Height
                                    <input
                                      type="number"
                                      min={1}
                                      max={20}
                                      aria-label={`${chart?.definition.name ?? item.chartId} height`}
                                      value={item.h}
                                      onChange={(e) => {
                                        const v = Number.parseInt(e.target.value, 10);
                                        if (Number.isFinite(v)) {
                                          updateLayoutItem(activeDashboard.id, item.chartId, {
                                            h: v,
                                          });
                                        }
                                      }}
                                      className="rounded border border-slate-300 bg-white px-1.5 py-1 text-xs"
                                    />
                                  </label>
                                </div>
                              </div>
                            );
                          })}
                      </div>
                    )}

                    {/* Dashboard filter definitions */}
                    <div className="rounded-md border border-slate-200 bg-slate-50 p-3">
                      <h3 className="mb-2 text-xs font-semibold uppercase tracking-wide text-slate-600">
                        Dashboard filters ({activeDashboard.definition.filters.length})
                      </h3>
                      <div className="mb-2 flex flex-wrap gap-2">
                        {activeDashboard.definition.filters.map((f) => (
                          <span
                            key={f.id}
                            className="inline-flex items-center gap-1.5 rounded border border-slate-200 bg-white px-2 py-1 text-xs text-slate-700"
                          >
                            <code className="font-mono font-semibold text-indigo-700">
                              {f.id}
                            </code>
                            <span>
                              {f.column} {f.operator}
                            </span>
                            <button
                              type="button"
                              onClick={() =>
                                removeFilterFromDashboard(activeDashboard.id, f.id)
                              }
                              className="text-red-600 hover:underline"
                            >
                              ×
                            </button>
                          </span>
                        ))}
                      </div>
                      <div className="flex flex-wrap items-end gap-2">
                        <input
                          type="text"
                          placeholder="Filter ID"
                          value={newFilterId}
                          onChange={(e) => setNewFilterId(e.target.value)}
                          className={`${fieldClass} w-28`}
                        />
                        <input
                          type="text"
                          placeholder="Column"
                          value={newFilterColumn}
                          onChange={(e) => setNewFilterColumn(e.target.value)}
                          className={`${fieldClass} w-32 font-mono`}
                        />
                        <select
                          value={newFilterOp}
                          onChange={(e) => setNewFilterOp(e.target.value as FilterOperator)}
                          className={fieldClass}
                        >
                          {FILTER_OPERATORS.map((op) => (
                            <option key={op} value={op}>
                              {op}
                            </option>
                          ))}
                        </select>
                        <input
                          type="text"
                          placeholder="Default (optional)"
                          value={newFilterDefault}
                          onChange={(e) => setNewFilterDefault(e.target.value)}
                          className={`${fieldClass} w-36`}
                        />
                        <button
                          type="button"
                          disabled={!newFilterId.trim() || !newFilterColumn.trim()}
                          onClick={() => addFilterToDashboard(activeDashboard.id)}
                          className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-xs font-medium text-slate-700 hover:bg-slate-100 disabled:opacity-50"
                        >
                          Add filter
                        </button>
                      </div>
                    </div>
                  </>
                )}
              </div>
            </div>
          )}

          {/* ======================== HISTORY & VCS TAB ======================== */}
          {subTab === "vcs" && (
            <VcsDrawer
              commits={commits}
              availableAssets={availableTargets}
              onRefreshAll={refreshWorkspace}
              hasDrafts={isDirty}
              onNotify={(msg) => setNotice(msg)}
            />
          )}
        </>
      )}

      <CommitModal
        open={commitModalOpen}
        mutations={mutations}
        headCommitId={headCommitId}
        busy={commitBusy}
        error={commitError}
        onClose={() => setCommitModalOpen(false)}
        onConfirm={onConfirmCommit}
      />
    </section>
  );
}
