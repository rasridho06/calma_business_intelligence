import { useEffect, useMemo, useState } from "react";

import { getLineageGraph, getLineageImpact, runContractCheck } from "./api";
import type {
  ContractCheckRunDto,
  ImpactAnalysisDto,
  LineageDirection,
  LineageGraphDto,
  LineageNodeDto,
} from "./api";
import { ContractResultView } from "./DbtPanel";
import { lineageColumns } from "./lineageLayout";
import { buttonClass, fieldClass, labelClass } from "./SchedulesPanel";
import { ErrorAlert, toStructuredError } from "./SyncPipelinesPanel";
import type { StructuredError } from "./SyncPipelinesPanel";

const KINDS: Record<LineageNodeDto["kind"], { label: string; tone: string }> = {
  source_table: { label: "Source table", tone: "border-l-slate-500" },
  sync_pipeline: { label: "Sync pipeline", tone: "border-l-sky-500" },
  warehouse_table: { label: "Warehouse table", tone: "border-l-slate-500" },
  dbt_source: { label: "dbt source", tone: "border-l-orange-400" },
  dbt_model: { label: "dbt model", tone: "border-l-orange-500" },
  dbt_test: { label: "dbt test", tone: "border-l-orange-300" },
  dataset: { label: "Dataset", tone: "border-l-indigo-500" },
  metric: { label: "Metric", tone: "border-l-indigo-500" },
  chart: { label: "Chart", tone: "border-l-indigo-500" },
  dashboard: { label: "Dashboard", tone: "border-l-emerald-500" },
};

const SEVERITY_TONES: Record<ImpactAnalysisDto["impacted"][number]["severity"], string> = {
  critical: "bg-red-100 text-red-800 ring-red-300",
  high: "bg-amber-100 text-amber-800 ring-amber-300",
  info: "bg-slate-100 text-slate-700 ring-slate-300",
};

const BOX = { width: 190, height: 48, columnGap: 60, rowGap: 14 };

/** Every process and asset, how they are connected, and what a change affects. */
export function LineagePanel(): React.JSX.Element {
  const [graph, setGraph] = useState<LineageGraphDto | null>(null);
  const [error, setError] = useState<StructuredError | null>(null);
  const [focusId, setFocusId] = useState<string | null>(null);
  const [direction, setDirection] = useState<LineageDirection>("both");
  const [search, setSearch] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [impact, setImpact] = useState<ImpactAnalysisDto | null>(null);
  const [impactError, setImpactError] = useState<StructuredError | null>(null);
  const [contractRun, setContractRun] = useState<ContractCheckRunDto | null>(null);
  const [contractError, setContractError] = useState<StructuredError | null>(null);
  const [contractBusy, setContractBusy] = useState(false);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    let stale = false;
    getLineageGraph(focusId, direction).then(
      (next) => {
        if (!stale) {
          setGraph(next);
          setError(null);
        }
      },
      (cause: unknown) => {
        if (!stale) {
          setError(toStructuredError(cause));
        }
      },
    );
    return () => {
      stale = true;
    };
  }, [focusId, direction, reload]);

  // Read from the newest graph, so the details do not go stale.
  const selected = graph?.nodes.find((node) => node.id === selectedId) ?? null;

  function clearImpact(): void {
    setImpact(null);
    setImpactError(null);
    setContractRun(null);
    setContractError(null);
  }

  async function checkContract(node: LineageNodeDto): Promise<void> {
    const target =
      node.kind === "dataset" && node.id.startsWith("dataset:")
        ? { type: "dataset" as const, id: node.id.slice("dataset:".length) }
        : node.kind === "dbt_model" && node.id.startsWith("dbt_model:")
          ? { type: "dbt_model" as const, id: node.id.slice("dbt_model:".length) }
          : null;
    if (target === null) {
      return;
    }
    setContractBusy(true);
    setContractError(null);
    try {
      setContractRun(await runContractCheck(target.type, target.id));
      setReload((n) => n + 1);
    } catch (cause) {
      setContractRun(null);
      setContractError(toStructuredError(cause));
    } finally {
      setContractBusy(false);
    }
  }

  async function analyse(nodeId: string): Promise<void> {
    setImpactError(null);
    try {
      const next = await getLineageImpact(nodeId);
      setImpact(next);
    } catch (cause) {
      setImpact(null);
      setImpactError(toStructuredError(cause));
    }
  }

  const layout = useMemo(() => {
    const nodes = graph?.nodes ?? [];
    const columns = lineageColumns(
      nodes.map((node) => node.id),
      graph?.edges ?? [],
    );
    const rows: number[] = [];
    const positions = new Map<string, { x: number; y: number }>();
    for (const node of nodes) {
      const column = columns.get(node.id) ?? 0;
      const row = rows[column] ?? 0;
      rows[column] = row + 1;
      positions.set(node.id, {
        x: column * (BOX.width + BOX.columnGap),
        y: row * (BOX.height + BOX.rowGap),
      });
    }
    return {
      positions,
      width: rows.length * (BOX.width + BOX.columnGap),
      height: Math.max(0, ...rows) * (BOX.height + BOX.rowGap),
    };
  }, [graph]);

  const wanted = search.trim().toLowerCase();
  const matches = (node: LineageNodeDto): boolean =>
    `${node.name} ${node.qualifiedName}`.toLowerCase().includes(wanted);
  // An impact result belongs to the node it was calculated for.
  const shownImpact = impact?.originNodeId === selectedId ? impact : null;
  const severities = new Map(shownImpact?.impacted.map((item) => [item.nodeId, item.severity]));

  return (
    <section
      aria-label="Lineage"
      className="flex flex-col gap-4 rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
    >
      <div>
        <h2 className="text-base font-semibold text-slate-900">Lineage</h2>
        <p className="mt-1 text-sm text-slate-600">
          How data moves from source tables through syncs and dbt to dashboards. Select an object to
          see its details and what a change of it affects.
        </p>
      </div>
      <div className="flex flex-wrap items-end gap-3">
        <div className="flex w-64 flex-col gap-1">
          <label className={labelClass} htmlFor="lineage-search">
            Find by name
          </label>
          <input
            id="lineage-search"
            className={fieldClass}
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
        </div>
        {focusId !== null && (
          <>
            <div className="flex w-56 flex-col gap-1">
              <label className={labelClass} htmlFor="lineage-direction">
                Show
              </label>
              <select
                id="lineage-direction"
                className={fieldClass}
                value={direction}
                onChange={(event) => setDirection(event.target.value as LineageDirection)}
              >
                <option value="both">What feeds it and uses it</option>
                <option value="upstream">What feeds it</option>
                <option value="downstream">What uses it</option>
              </select>
            </div>
            <button type="button" className={buttonClass} onClick={() => setFocusId(null)}>
              Show everything
            </button>
          </>
        )}
        <button
          type="button"
          className={buttonClass}
          onClick={() => {
            clearImpact();
            setReload((n) => n + 1);
          }}
        >
          Refresh
        </button>
      </div>

      {error !== null && <ErrorAlert error={error} />}
      {graph === null && error === null && <p className="text-sm text-slate-600">Loading…</p>}
      {graph?.nodes.length === 0 && (
        <p className="text-sm text-slate-600">
          Nothing to show yet. Create a sync pipeline, a dbt project, or a dataset.
        </p>
      )}
      {graph !== null && graph.nodes.length > 0 && (
        <div
          role="group"
          aria-label="Lineage map"
          className="max-h-[32rem] overflow-auto rounded-md border border-slate-200 bg-slate-50 p-4"
        >
          <div className="relative" style={{ width: layout.width, height: layout.height }}>
            <svg
              aria-hidden="true"
              className="absolute inset-0 text-slate-400"
              width={layout.width}
              height={layout.height}
            >
              {graph.edges.map((edge) => {
                const from = layout.positions.get(edge.sourceNodeId);
                const to = layout.positions.get(edge.targetNodeId);
                if (from === undefined || to === undefined) {
                  return null;
                }
                const [x1, y1] = [from.x + BOX.width, from.y + BOX.height / 2];
                const [x2, y2] = [to.x, to.y + BOX.height / 2];
                const bend = BOX.columnGap / 2;
                const active = edge.sourceNodeId === selectedId || edge.targetNodeId === selectedId;
                return (
                  <path
                    key={edge.id}
                    d={`M${x1},${y1} C${x1 + bend},${y1} ${x2 - bend},${y2} ${x2},${y2}`}
                    fill="none"
                    stroke="currentColor"
                    className={active ? "text-indigo-600" : ""}
                    strokeWidth={active ? 2 : 1}
                  />
                );
              })}
            </svg>
            {graph.nodes.map((node) => {
              const kind = KINDS[node.kind];
              const severity = severities.get(node.id);
              const ring =
                node.id === selectedId
                  ? "ring-2 ring-indigo-500"
                  : severity === "critical"
                    ? "ring-2 ring-red-500"
                    : severity === "high"
                      ? "ring-2 ring-amber-400"
                      : "";
              return (
                <button
                  key={node.id}
                  type="button"
                  aria-pressed={node.id === selectedId}
                  title={node.qualifiedName}
                  onClick={() => {
                    setSelectedId(node.id);
                    clearImpact();
                  }}
                  className={`absolute flex flex-col justify-center rounded-md border border-l-4 border-slate-300 bg-white px-2 text-left hover:bg-indigo-50 ${kind.tone} ${ring} ${
                    node.materializedInWarehouse ? "" : "border-dashed"
                  } ${matches(node) ? "" : "opacity-25"}`}
                  style={{
                    left: layout.positions.get(node.id)?.x,
                    top: layout.positions.get(node.id)?.y,
                    width: BOX.width,
                    height: BOX.height,
                  }}
                >
                  <span className="truncate text-sm font-medium text-slate-900">{node.name}</span>
                  <span className="truncate text-xs text-slate-600">
                    {kind.label}
                    {node.isPublished && " · published"}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      )}

      {selected !== null && (
        <section
          aria-label={`Details of ${selected.name}`}
          className="flex flex-col gap-3 rounded-md border border-slate-200 p-4"
        >
          <div>
            <h3 className="text-sm font-semibold break-words text-slate-900">{selected.name}</h3>
            <p className="text-xs break-words text-slate-600">
              {KINDS[selected.kind].label} · {selected.qualifiedName}
            </p>
          </div>
          {!selected.materializedInWarehouse && (
            <p className="text-sm text-amber-800">
              Not in the table list. It may not exist yet, or the connector has not been tested since
              it was created.
            </p>
          )}
          {selected.contractStatus !== "none" && (
            <p className="text-sm text-slate-700">Data contract: {selected.contractStatus}</p>
          )}
          {(selected.kind === "sync_pipeline" || selected.kind === "dbt_model") && (
            <p className="text-sm text-slate-700">
              Schedules:{" "}
              {selected.schedules.length === 0
                ? "none"
                : selected.schedules
                    .map((schedule) => (schedule.paused ? `${schedule.name} (paused)` : schedule.name))
                    .join(", ")}
            </p>
          )}
          <div className="flex flex-wrap gap-2">
            <button type="button" className={buttonClass} onClick={() => setFocusId(selected.id)}>
              Show only connected objects
            </button>
            <button
              type="button"
              className={buttonClass}
              onClick={() => void analyse(selected.id)}
            >
              Run impact analysis
            </button>
            {(selected.kind === "dbt_model" ||
              (selected.kind === "dataset" && selected.contractStatus !== "none")) && (
              <button
                type="button"
                disabled={contractBusy}
                className={buttonClass}
                onClick={() => void checkContract(selected)}
              >
                {contractBusy ? "Checking…" : "Check contract"}
              </button>
            )}
          </div>
          {contractError !== null && <ErrorAlert error={contractError} />}
          {contractRun !== null && (
            <div className="rounded-md border border-slate-200 bg-slate-50 p-3">
              <ContractResultView run={contractRun} />
            </div>
          )}
          {impactError !== null && <ErrorAlert error={impactError} />}
          {shownImpact !== null && <ImpactResult impact={shownImpact} />}
        </section>
      )}
    </section>
  );
}

function ImpactResult({ impact }: { impact: ImpactAnalysisDto }): React.JSX.Element {
  const critical = impact.summary.criticalPublishedDashboards;
  return (
    <div className="flex flex-col gap-2">
      <p
        role="status"
        className={`rounded-md border px-3 py-2 text-sm ${
          critical > 0
            ? "border-red-200 bg-red-50 text-red-800"
            : "border-slate-200 bg-slate-50 text-slate-700"
        }`}
      >
        A change affects {critical} published {critical === 1 ? "dashboard" : "dashboards"} and{" "}
        {impact.impacted.length - critical} other{" "}
        {impact.impacted.length - critical === 1 ? "object" : "objects"}.
        {impact.truncated && " More objects lie further away and are not listed."}
      </p>
      {impact.impacted.length > 0 && (
        <div className="overflow-x-auto">
          <table aria-label="Affected objects" className="w-full text-left text-sm">
            <thead className="text-xs text-slate-600">
              <tr>
                <th className="py-1 pr-3 font-medium">Severity</th>
                <th className="py-1 pr-3 font-medium">Object</th>
                <th className="py-1 pr-3 font-medium">Steps away</th>
                <th className="py-1 font-medium">Why</th>
              </tr>
            </thead>
            <tbody>
              {impact.impacted.map((item) => (
                <tr key={item.nodeId} className="border-t border-slate-100 align-top">
                  <td className="py-1.5 pr-3">
                    <span
                      className={`rounded-full px-2 py-0.5 text-xs font-semibold ring-1 ${SEVERITY_TONES[item.severity]}`}
                    >
                      {item.severity}
                    </span>
                  </td>
                  <td className="py-1.5 pr-3 break-words text-slate-900">
                    {item.name}{" "}
                    <span className="text-xs text-slate-600">{KINDS[item.kind].label}</span>
                  </td>
                  <td className="py-1.5 pr-3 text-slate-700">{item.distance}</td>
                  <td className="py-1.5 text-slate-700">
                    {item.reason}
                    {item.pinnedCommitId !== null && (
                      <span className="font-mono text-xs"> {item.pinnedCommitId.slice(0, 8)}</span>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
