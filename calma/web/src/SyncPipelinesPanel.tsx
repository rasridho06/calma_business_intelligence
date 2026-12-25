import { useCallback, useEffect, useState } from "react";
import type { FormEvent } from "react";

import {
  ApiError,
  createSyncPipeline,
  deleteSyncPipeline,
  getSyncPipeline,
  listOwners,
  listSyncPipelines,
  listSyncRuns,
  triggerSyncRun,
} from "./api";
import type {
  ActivityRunDto,
  ActivityTarget,
  ConnectorDto,
  CreateSyncPipelinePayload,
  CursorType,
  AlertDeliveryDto,
  ScheduleFireDto,
  SchemaPolicy,
  SyncMode,
  SyncPipelineDetailDto,
  SyncPipelineDto,
  SyncRunDto,
  UserDto,
  UserRefDto,
} from "./api";
import { parseCommaList } from "./CommaListInput";

export interface StructuredError {
  code: string;
  message: string;
  details?: unknown;
}

export function toStructuredError(error: unknown): StructuredError {
  if (error instanceof ApiError) {
    return {
      code: error.code,
      message: error.message,
      details: error.details,
    };
  }
  if (error instanceof Error) {
    return { code: "ERROR", message: error.message };
  }
  return { code: "ERROR", message: "an unexpected error occurred" };
}

export function ErrorAlert({ error }: { error: StructuredError }): React.JSX.Element {
  return (
    <div
      role="alert"
      aria-live="assertive"
      className="rounded-md border border-red-200 bg-red-50 px-3.5 py-2.5 text-sm text-red-800"
    >
      <div className="flex flex-wrap items-baseline gap-2 break-words">
        <span className="rounded bg-red-100 px-1.5 py-0.5 font-mono text-xs font-semibold text-red-900">
          {error.code}
        </span>
        <span>{error.message}</span>
      </div>
      {error.details !== undefined && error.details !== null && (
        <pre className="mt-2 overflow-x-auto rounded bg-red-100/70 p-2 font-mono text-xs text-red-900">
          {typeof error.details === "string"
            ? error.details
            : JSON.stringify(error.details, null, 2)}
        </pre>
      )}
    </div>
  );
}

type RunStatus =
  | ActivityRunDto["status"]
  | ScheduleFireDto["status"]
  | AlertDeliveryDto["status"];

export function RunStatusBadge({ status }: { status: RunStatus }): React.JSX.Element {
  const palette: Record<RunStatus, string> = {
    queued: "bg-slate-100 text-slate-700 ring-slate-300",
    running: "bg-indigo-100 text-indigo-800 ring-indigo-300",
    success: "bg-emerald-100 text-emerald-800 ring-emerald-300",
    failed: "bg-red-100 text-red-800 ring-red-300",
    cancelled: "bg-slate-100 text-slate-700 ring-slate-300",
    paused_schema_drift: "bg-amber-100 text-amber-800 ring-amber-300",
    open: "bg-indigo-100 text-indigo-800 ring-indigo-300",
    missed: "bg-amber-100 text-amber-800 ring-amber-300",
    skipped_overlap: "bg-amber-100 text-amber-800 ring-amber-300",
    pending: "bg-indigo-100 text-indigo-800 ring-indigo-300",
    sent: "bg-emerald-100 text-emerald-800 ring-emerald-300",
  };
  return (
    <span
      className={`inline-flex items-center rounded-full px-2 py-0.5 text-xs font-semibold ring-1 ${palette[status]}`}
    >
      {status}
    </span>
  );
}

type ParsedOptionalInt =
  | { ok: true; value: number | undefined }
  | { ok: false; message: string };

function parseOptionalInt(raw: string, fieldLabel: string): ParsedOptionalInt {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return { ok: true, value: undefined };
  }
  if (!/^-?\d+$/.test(trimmed)) {
    return {
      ok: false,
      message: `${fieldLabel} must be an integer (got "${trimmed}").`,
    };
  }
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed)) {
    return {
      ok: false,
      message: `${fieldLabel} is outside the safe integer range.`,
    };
  }
  return { ok: true, value: parsed };
}

export function SyncPipelinesPanel({
  user,
  connectors,
  onShowActivity,
}: {
  user: UserDto;
  connectors: ConnectorDto[];
  onShowActivity: (target: ActivityTarget) => void;
}): React.JSX.Element {
  const pgConnectors = connectors.filter((c) => c.type === "postgres");
  const chConnectors = connectors.filter((c) => c.type === "clickhouse");

  const connectorLabel = useCallback(
    (id: string): string => {
      const match = connectors.find((c) => c.id === id);
      return match ? match.name : id;
    },
    [connectors],
  );

  // Pipeline list state.
  const [pipelines, setPipelines] = useState<SyncPipelineDto[]>([]);
  const [loading, setLoading] = useState(false);
  const [listError, setListError] = useState<StructuredError | null>(null);

  // Create form state.
  const [name, setName] = useState("");
  const [sourceConnectorId, setSourceConnectorId] = useState("");
  const [sourceSchema, setSourceSchema] = useState("public");
  const [sourceTable, setSourceTable] = useState("");
  const [targetConnectorId, setTargetConnectorId] = useState("");
  const [targetDatabase, setTargetDatabase] = useState("default");
  const [targetTable, setTargetTable] = useState("");
  const [primaryKey, setPrimaryKey] = useState("id");
  const [mode, setMode] = useState<SyncMode>("incremental");
  const [cursorColumn, setCursorColumn] = useState("updated_at");
  const [cursorType, setCursorType] = useState<CursorType>("timestamp");
  const [cursorLookbackSeconds, setCursorLookbackSeconds] = useState("300");
  const [cursorSafetyLagSeconds, setCursorSafetyLagSeconds] = useState("0");
  const [batchSize, setBatchSize] = useState("10000");
  const [schemaPolicy, setSchemaPolicy] = useState<SchemaPolicy>("auto_add_nullable");
  const [excludeColumns, setExcludeColumns] = useState("");
  const [description, setDescription] = useState("");
  const [ownerId, setOwnerId] = useState(user.id);
  const [owners, setOwners] = useState<UserRefDto[]>([]);
  const [createBusy, setCreateBusy] = useState(false);
  const [createError, setCreateError] = useState<StructuredError | null>(null);

  // Per-pipeline actions and run history.
  const [actionBusyId, setActionBusyId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [actionError, setActionError] = useState<StructuredError | null>(null);
  const [expandedId, setExpandedId] = useState<string | null>(null);
  const [runsByPipeline, setRunsByPipeline] = useState<Record<string, SyncRunDto[]>>({});
  const [detailsByPipeline, setDetailsByPipeline] = useState<
    Record<string, SyncPipelineDetailDto>
  >({});
  const [runsBusyId, setRunsBusyId] = useState<string | null>(null);
  const [runsErrorByPipeline, setRunsErrorByPipeline] = useState<
    Record<string, StructuredError | null>
  >({});
  const [detailErrorByPipeline, setDetailErrorByPipeline] = useState<
    Record<string, StructuredError | null>
  >({});

  const effectiveSourceConnectorId =
    pgConnectors.length > 0
      ? pgConnectors.some((c) => c.id === sourceConnectorId)
        ? sourceConnectorId
        : pgConnectors[0].id
      : sourceConnectorId;

  const effectiveTargetConnectorId =
    chConnectors.length > 0
      ? chConnectors.some((c) => c.id === targetConnectorId)
        ? targetConnectorId
        : chConnectors[0].id
      : targetConnectorId;

  const refreshPipelines = useCallback(async () => {
    setLoading(true);
    setListError(null);
    try {
      setPipelines(await listSyncPipelines());
    } catch (cause) {
      setListError(toStructuredError(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refreshPipelines();
  }, [refreshPipelines]);

  useEffect(() => {
    listOwners().then(setOwners, (cause: unknown) => setCreateError(toStructuredError(cause)));
  }, []);

  const loadPipelineHistory = useCallback(async (pipelineId: string) => {
    setRunsBusyId(pipelineId);
    setRunsErrorByPipeline((prev) => ({ ...prev, [pipelineId]: null }));
    setDetailErrorByPipeline((prev) => ({ ...prev, [pipelineId]: null }));
    try {
      const [runsResult, detailResult] = await Promise.allSettled([
        listSyncRuns(pipelineId),
        getSyncPipeline(pipelineId),
      ]);
      if (runsResult.status === "fulfilled") {
        setRunsByPipeline((prev) => ({ ...prev, [pipelineId]: runsResult.value }));
      } else {
        setRunsErrorByPipeline((prev) => ({
          ...prev,
          [pipelineId]: toStructuredError(runsResult.reason),
        }));
      }
      if (detailResult.status === "fulfilled") {
        setDetailsByPipeline((prev) => ({ ...prev, [pipelineId]: detailResult.value }));
      } else {
        setDetailErrorByPipeline((prev) => ({
          ...prev,
          [pipelineId]: toStructuredError(detailResult.reason),
        }));
      }
    } finally {
      setRunsBusyId(null);
    }
  }, []);

  function onModeChange(next: SyncMode): void {
    setMode(next);
    if (next === "full_snapshot") {
      setCursorLookbackSeconds("0");
    } else if (cursorType === "timestamp") {
      setCursorLookbackSeconds("300");
    } else {
      setCursorLookbackSeconds("0");
    }
  }

  function onCursorTypeChange(next: CursorType): void {
    setCursorType(next);
    setCursorLookbackSeconds(next === "timestamp" ? "300" : "0");
  }

  async function onCreateSubmit(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    setCreateError(null);
    setActionNotice(null);
    setActionError(null);

    const parsedBatchSize = parseOptionalInt(batchSize, "batchSize");
    if (!parsedBatchSize.ok) {
      setCreateError({ code: "VALIDATION_ERROR", message: parsedBatchSize.message });
      return;
    }

    let lookbackValue: number | undefined = 0;
    let safetyLagValue: number | undefined = 0;
    if (mode === "incremental") {
      const parsedLookback = parseOptionalInt(
        cursorLookbackSeconds,
        "cursorLookbackSeconds",
      );
      if (!parsedLookback.ok) {
        setCreateError({ code: "VALIDATION_ERROR", message: parsedLookback.message });
        return;
      }
      const parsedSafetyLag = parseOptionalInt(
        cursorSafetyLagSeconds,
        "cursorSafetyLagSeconds",
      );
      if (!parsedSafetyLag.ok) {
        setCreateError({ code: "VALIDATION_ERROR", message: parsedSafetyLag.message });
        return;
      }
      lookbackValue = parsedLookback.value;
      safetyLagValue = parsedSafetyLag.value;
    }

    setCreateBusy(true);

    const parsedExclude = parseCommaList(excludeColumns);
    const payload: CreateSyncPipelinePayload = {
      name: name.trim(),
      sourceConnectorId: effectiveSourceConnectorId.trim(),
      sourceSchema: sourceSchema.trim(),
      sourceTable: sourceTable.trim(),
      targetConnectorId: effectiveTargetConnectorId.trim(),
      targetDatabase: targetDatabase.trim(),
      targetTable: targetTable.trim(),
      primaryKey: parseCommaList(primaryKey),
      mode,
      cursorColumn: mode === "incremental" ? cursorColumn.trim() || undefined : undefined,
      cursorType: mode === "incremental" ? cursorType : undefined,
      schemaPolicy,
      batchSize: parsedBatchSize.value,
      cursorLookbackSeconds: lookbackValue,
      cursorSafetyLagSeconds: safetyLagValue,
      excludeColumns: parsedExclude.length > 0 ? parsedExclude : undefined,
      description,
      ownerId,
    };

    try {
      const created = await createSyncPipeline(payload);
      setName("");
      setSourceTable("");
      setTargetTable("");
      setExcludeColumns("");
      setDescription("");
      setOwnerId(user.id);
      setActionNotice(`Created sync pipeline "${created.name}".`);
      await refreshPipelines();
    } catch (cause) {
      setCreateError(toStructuredError(cause));
    } finally {
      setCreateBusy(false);
    }
  }

  async function onRunNow(pipeline: SyncPipelineDto): Promise<void> {
    setActionBusyId(pipeline.id);
    setActionNotice(null);
    setActionError(null);
    try {
      const run = await triggerSyncRun(pipeline.id);
      setActionNotice(
        `Queued run #${run.runSeq} for "${pipeline.name}" (status: ${run.status}).`,
      );
      setExpandedId(pipeline.id);
      await loadPipelineHistory(pipeline.id);
      await refreshPipelines();
    } catch (cause) {
      setActionError(toStructuredError(cause));
    } finally {
      setActionBusyId(null);
    }
  }

  async function onDelete(pipeline: SyncPipelineDto): Promise<void> {
    setActionBusyId(pipeline.id);
    setActionNotice(null);
    setActionError(null);
    try {
      await deleteSyncPipeline(pipeline.id);
      setConfirmDeleteId(null);
      if (expandedId === pipeline.id) {
        setExpandedId(null);
      }
      setActionNotice(`Deleted sync pipeline "${pipeline.name}".`);
      await refreshPipelines();
    } catch (cause) {
      setActionError(toStructuredError(cause));
    } finally {
      setActionBusyId(null);
    }
  }

  function onToggleHistory(pipelineId: string): void {
    if (expandedId === pipelineId) {
      setExpandedId(null);
      return;
    }
    setExpandedId(pipelineId);
    void loadPipelineHistory(pipelineId);
  }

  const fieldClass =
    "w-full min-w-0 rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm text-slate-900 shadow-sm outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200";

  return (
    <div className="flex flex-col gap-6">
      {actionNotice !== null && (
        <p
          role="status"
          aria-live="polite"
          className="rounded-md border border-emerald-200 bg-emerald-50 px-3 py-2 text-sm text-emerald-800"
        >
          {actionNotice}
        </p>
      )}
      {actionError !== null && <ErrorAlert error={actionError} />}

      {/* Create Sync Pipeline Form */}
      <section className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
        <div className="mb-4">
          <h2 className="text-base font-semibold text-slate-900">Create sync pipeline</h2>
          <p className="mt-0.5 text-xs text-slate-500">
            Stream PostgreSQL tables to ClickHouse ReplacingMergeTree targets using bounded
            Apache Arrow batches.
          </p>
        </div>

        <form
          noValidate
          className="flex flex-col gap-4"
          onSubmit={(event) => {
            void onCreateSubmit(event);
          }}
        >
          <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
            <div className="flex flex-col gap-1">
              <label htmlFor="sync-name" className="text-xs font-medium text-slate-700">
                Pipeline name
              </label>
              <input
                id="sync-name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="Orders PG to CH"
                className={fieldClass}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-mode" className="text-xs font-medium text-slate-700">
                Mode
              </label>
              <select
                id="sync-mode"
                value={mode}
                onChange={(e) => onModeChange(e.target.value as SyncMode)}
                className={fieldClass}
              >
                <option value="incremental">incremental</option>
                <option value="full_snapshot">full_snapshot</option>
              </select>
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-schema-policy" className="text-xs font-medium text-slate-700">
                Schema policy
              </label>
              <select
                id="sync-schema-policy"
                value={schemaPolicy}
                onChange={(e) => setSchemaPolicy(e.target.value as SchemaPolicy)}
                className={fieldClass}
              >
                <option value="auto_add_nullable">auto_add_nullable</option>
                <option value="pause_and_warn">pause_and_warn</option>
              </select>
            </div>
          </div>

          <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
            <div className="flex flex-col gap-1 md:col-span-2">
              <label htmlFor="sync-description" className="text-xs font-medium text-slate-700">
                Description
              </label>
              <textarea
                id="sync-description"
                rows={2}
                maxLength={2000}
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                placeholder="What this pipeline is for and who uses the result"
                className={fieldClass}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-owner" className="text-xs font-medium text-slate-700">
                Owner
              </label>
              <select
                id="sync-owner"
                value={ownerId}
                onChange={(e) => setOwnerId(e.target.value)}
                className={fieldClass}
              >
                {(owners.length > 0 ? owners : [user]).map((o) => (
                  <option key={o.id} value={o.id}>
                    {o.name}
                  </option>
                ))}
              </select>
            </div>
          </div>

          {mode === "incremental" ? (
            <p
              role="note"
              className="rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-900"
            >
              <strong>Incremental mode limitation (FR-11):</strong> Hard deletes in the source
              table are not propagated until a <code>full_snapshot</code> run or future CDC.
            </p>
          ) : (
            <p
              role="note"
              className="rounded-md border border-sky-200 bg-sky-50 px-3 py-2 text-xs text-sky-900"
            >
              <strong>Full snapshot:</strong> Stages rows in a temporary table and swaps
              atomically via <code>EXCHANGE TABLES</code> (requires an <code>Atomic</code>{" "}
              ClickHouse database). Source deletes are propagated.
            </p>
          )}

          <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
            <div className="flex flex-col gap-1">
              <label htmlFor="sync-source-connector" className="text-xs font-medium text-slate-700">
                Source PostgreSQL connector
              </label>
              {pgConnectors.length > 0 ? (
                <select
                  id="sync-source-connector"
                  value={effectiveSourceConnectorId}
                  onChange={(e) => setSourceConnectorId(e.target.value)}
                  className={fieldClass}
                >
                  {pgConnectors.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name} ({c.status})
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  id="sync-source-connector"
                  value={sourceConnectorId}
                  onChange={(e) => setSourceConnectorId(e.target.value)}
                  placeholder="PostgreSQL connector ID"
                  className={fieldClass}
                />
              )}
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-source-schema" className="text-xs font-medium text-slate-700">
                Source schema
              </label>
              <input
                id="sync-source-schema"
                value={sourceSchema}
                onChange={(e) => setSourceSchema(e.target.value)}
                placeholder="public"
                className={fieldClass}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-source-table" className="text-xs font-medium text-slate-700">
                Source table
              </label>
              <input
                id="sync-source-table"
                value={sourceTable}
                onChange={(e) => setSourceTable(e.target.value)}
                placeholder="orders"
                className={fieldClass}
              />
            </div>
          </div>

          <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
            <div className="flex flex-col gap-1">
              <label htmlFor="sync-target-connector" className="text-xs font-medium text-slate-700">
                Target ClickHouse connector
              </label>
              {chConnectors.length > 0 ? (
                <select
                  id="sync-target-connector"
                  value={effectiveTargetConnectorId}
                  onChange={(e) => setTargetConnectorId(e.target.value)}
                  className={fieldClass}
                >
                  {chConnectors.map((c) => (
                    <option key={c.id} value={c.id}>
                      {c.name} ({c.status})
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  id="sync-target-connector"
                  value={targetConnectorId}
                  onChange={(e) => setTargetConnectorId(e.target.value)}
                  placeholder="ClickHouse connector ID"
                  className={fieldClass}
                />
              )}
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-target-database" className="text-xs font-medium text-slate-700">
                Target database
              </label>
              <input
                id="sync-target-database"
                value={targetDatabase}
                onChange={(e) => setTargetDatabase(e.target.value)}
                placeholder="analytics"
                className={fieldClass}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-target-table" className="text-xs font-medium text-slate-700">
                Target table
              </label>
              <input
                id="sync-target-table"
                value={targetTable}
                onChange={(e) => setTargetTable(e.target.value)}
                placeholder="orders"
                className={fieldClass}
              />
            </div>
          </div>

          <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
            <div className="flex flex-col gap-1">
              <label htmlFor="sync-primary-key" className="text-xs font-medium text-slate-700">
                Primary key (comma-separated)
              </label>
              <input
                id="sync-primary-key"
                value={primaryKey}
                onChange={(e) => setPrimaryKey(e.target.value)}
                placeholder="id"
                className={fieldClass}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-batch-size" className="text-xs font-medium text-slate-700">
                Batch size (rows)
              </label>
              <input
                id="sync-batch-size"
                type="number"
                value={batchSize}
                onChange={(e) => setBatchSize(e.target.value)}
                className={fieldClass}
              />
            </div>

            <div className="flex flex-col gap-1">
              <label htmlFor="sync-exclude-columns" className="text-xs font-medium text-slate-700">
                Exclude columns (comma-separated)
              </label>
              <input
                id="sync-exclude-columns"
                value={excludeColumns}
                onChange={(e) => setExcludeColumns(e.target.value)}
                placeholder="raw_payload, legacy_blob"
                className={fieldClass}
              />
            </div>
          </div>

          {mode === "incremental" && (
            <div className="grid grid-cols-1 gap-3 md:grid-cols-4">
              <div className="flex flex-col gap-1">
                <label htmlFor="sync-cursor-column" className="text-xs font-medium text-slate-700">
                  Cursor column
                </label>
                <input
                  id="sync-cursor-column"
                  value={cursorColumn}
                  onChange={(e) => setCursorColumn(e.target.value)}
                  placeholder="updated_at"
                  className={fieldClass}
                />
              </div>

              <div className="flex flex-col gap-1">
                <label htmlFor="sync-cursor-type" className="text-xs font-medium text-slate-700">
                  Cursor type
                </label>
                <select
                  id="sync-cursor-type"
                  value={cursorType}
                  onChange={(e) => onCursorTypeChange(e.target.value as CursorType)}
                  className={fieldClass}
                >
                  <option value="timestamp">timestamp</option>
                  <option value="int64">int64</option>
                  <option value="text">text</option>
                </select>
              </div>

              <div className="flex flex-col gap-1">
                <label htmlFor="sync-lookback" className="text-xs font-medium text-slate-700">
                  Cursor lookback (s)
                </label>
                <input
                  id="sync-lookback"
                  type="number"
                  value={cursorLookbackSeconds}
                  onChange={(e) => setCursorLookbackSeconds(e.target.value)}
                  className={fieldClass}
                />
              </div>

              <div className="flex flex-col gap-1">
                <label htmlFor="sync-safety-lag" className="text-xs font-medium text-slate-700">
                  Safety lag (s)
                </label>
                <input
                  id="sync-safety-lag"
                  type="number"
                  value={cursorSafetyLagSeconds}
                  onChange={(e) => setCursorSafetyLagSeconds(e.target.value)}
                  className={fieldClass}
                />
              </div>
            </div>
          )}

          {createError !== null && <ErrorAlert error={createError} />}

          <div>
            <button
              type="submit"
              disabled={createBusy}
              className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-semibold text-white shadow-sm hover:bg-indigo-700 disabled:opacity-60"
            >
              {createBusy ? "Creating…" : "Create pipeline"}
            </button>
          </div>
        </form>
      </section>

      {/* Pipeline List & Expandable Run History */}
      <section className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
        <div className="mb-4 flex items-center justify-between gap-3">
          <h2 className="text-base font-semibold text-slate-900">
            Sync pipelines ({pipelines.length})
          </h2>
          <button
            type="button"
            disabled={loading}
            onClick={() => {
              void refreshPipelines();
            }}
            className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-60"
          >
            {loading ? "Refreshing…" : "Refresh"}
          </button>
        </div>

        {listError !== null && (
          <div className="mb-3">
            <ErrorAlert error={listError} />
          </div>
        )}

        {pipelines.length === 0 ? (
          <p className="text-sm text-slate-600">
            No sync pipelines yet. Configure a PostgreSQL source and ClickHouse target above to
            start syncing.
          </p>
        ) : (
          <div className="flex flex-col gap-4">
            {pipelines.map((p) => {
              const isExpanded = expandedId === p.id;
              const runs = runsByPipeline[p.id];
              const detail = detailsByPipeline[p.id];
              const runsError = runsErrorByPipeline[p.id];
              const detailError = detailErrorByPipeline[p.id];
              const busy = actionBusyId === p.id;
              return (
                <div key={p.id} className="rounded-md border border-slate-200 p-4">
                  <div className="flex flex-wrap items-start justify-between gap-3">
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="text-sm font-semibold text-slate-900">{p.name}</span>
                        <span className="rounded bg-slate-100 px-2 py-0.5 font-mono text-xs text-slate-700">
                          {p.mode}
                        </span>
                        <span
                          className={`inline-flex items-center rounded-full px-2 py-0.5 text-xs font-medium ring-1 ${
                            p.deletesPropagated
                              ? "bg-emerald-50 text-emerald-800 ring-emerald-200"
                              : "bg-amber-50 text-amber-800 ring-amber-200"
                          }`}
                        >
                          {p.deletesPropagated
                            ? "Deletes propagated"
                            : "Deletes not propagated"}
                        </span>
                      </div>

                      <div className="break-all font-mono text-xs text-slate-600">
                        {connectorLabel(p.sourceConnectorId)}.{p.sourceSchema}.{p.sourceTable}
                        {" → "}
                        {connectorLabel(p.targetConnectorId)}.{p.targetDatabase}.{p.targetTable}
                      </div>

                      {p.description !== "" && (
                        <p className="whitespace-pre-wrap break-words text-xs text-slate-700">
                          {p.description}
                        </p>
                      )}

                      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-slate-500">
                        <span>
                          Owner:{" "}
                          <span className="text-slate-700">
                            {p.owner.name}
                            {p.owner.disabled && " (Disabled)"}
                          </span>
                        </span>
                        <span>
                          PK: <span className="font-mono text-slate-700">{p.primaryKey.join(", ")}</span>
                        </span>
                        <span>
                          Policy: <span className="font-mono text-slate-700">{p.schemaPolicy}</span>
                        </span>
                        <span>
                          Batch: <span className="font-mono text-slate-700">{p.batchSize.toLocaleString()}</span>
                        </span>
                        {p.cursorColumn && (
                          <span>
                            Cursor:{" "}
                            <span className="font-mono text-slate-700">
                              {p.cursorColumn} ({p.cursorType ?? "—"})
                            </span>
                          </span>
                        )}
                        <span>
                          Last cursor:{" "}
                          <span className="font-mono text-slate-700">
                            {p.lastCursorValue ?? "—"}
                          </span>
                        </span>
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center gap-2">
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => {
                          void onRunNow(p);
                        }}
                        className="rounded-md border border-indigo-300 bg-indigo-50 px-3 py-1 text-xs font-semibold text-indigo-700 hover:bg-indigo-100 disabled:opacity-60"
                      >
                        {busy ? "Working…" : "Run now"}
                      </button>
                      <button
                        type="button"
                        onClick={() => onToggleHistory(p.id)}
                        className="rounded-md border border-slate-300 bg-white px-3 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50"
                      >
                        {isExpanded ? "Hide history" : "Run history"}
                      </button>
                      <button
                        type="button"
                        onClick={() => onShowActivity({ id: p.id, name: p.name, kind: "process" })}
                        className="rounded-md border border-slate-300 bg-white px-3 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50"
                      >
                        Activity
                      </button>
                      {confirmDeleteId === p.id ? (
                        <>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => {
                              void onDelete(p);
                            }}
                            className="rounded-md bg-red-600 px-3 py-1 text-xs font-semibold text-white hover:bg-red-700 disabled:opacity-60"
                          >
                            Confirm delete
                          </button>
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => setConfirmDeleteId(null)}
                            className="rounded-md border border-slate-300 bg-white px-3 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50"
                          >
                            Cancel
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          disabled={busy}
                          onClick={() => setConfirmDeleteId(p.id)}
                          className="rounded-md border border-red-200 bg-white px-3 py-1 text-xs font-medium text-red-700 hover:bg-red-50 disabled:opacity-60"
                        >
                          Delete
                        </button>
                      )}
                    </div>
                  </div>

                  {isExpanded && (
                    <div className="mt-4 border-t border-slate-200 pt-3">
                      <div className="mb-2 flex items-center justify-between gap-2">
                        <h3 className="text-xs font-semibold uppercase tracking-wide text-slate-600">
                          Run history
                        </h3>
                        <button
                          type="button"
                          disabled={runsBusyId === p.id}
                          onClick={() => {
                            void loadPipelineHistory(p.id);
                          }}
                          className="rounded border border-slate-300 bg-white px-2 py-0.5 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-60"
                        >
                          {runsBusyId === p.id ? "Refreshing…" : "Refresh runs"}
                        </button>
                      </div>

                      {detailError && (
                        <div className="mb-3">
                          <ErrorAlert error={detailError} />
                        </div>
                      )}

                      {detail && detail.warnings.length > 0 && (
                        <div className="mb-3 rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-900">
                          {detail.warnings.map((w, idx) => (
                            <p key={idx}>{w}</p>
                          ))}
                        </div>
                      )}

                      {runsError && (
                        <div className="mb-3">
                          <ErrorAlert error={runsError} />
                        </div>
                      )}

                      {runs === undefined ? (
                        <p className="text-xs text-slate-500">Loading run history…</p>
                      ) : runs.length === 0 ? (
                        <p className="text-xs text-slate-500">No runs recorded yet.</p>
                      ) : (
                        <div className="overflow-x-auto">
                          <table className="w-full border-collapse text-left text-xs">
                            <thead>
                              <tr className="border-b border-slate-200 text-slate-500">
                                <th className="py-1.5 pr-3 font-semibold">Run #</th>
                                <th className="py-1.5 pr-3 font-semibold">Status</th>
                                <th className="py-1.5 pr-3 font-semibold">Rows read / written</th>
                                <th className="py-1.5 pr-3 font-semibold">Null cursor skipped</th>
                                <th className="py-1.5 pr-3 font-semibold">Cursor</th>
                                <th className="py-1.5 font-semibold">Error</th>
                              </tr>
                            </thead>
                            <tbody>
                              {runs.map((run) => (
                                <tr
                                  key={run.id}
                                  className="border-b border-slate-100 last:border-0"
                                >
                                  <td className="py-1.5 pr-3 font-mono text-slate-700">
                                    {run.runSeq}
                                  </td>
                                  <td className="py-1.5 pr-3">
                                    <RunStatusBadge status={run.status} />
                                  </td>
                                  <td className="py-1.5 pr-3 font-mono text-slate-700">
                                    {run.rowsRead.toLocaleString()} /{" "}
                                    {run.rowsWritten.toLocaleString()}
                                  </td>
                                  <td className="py-1.5 pr-3 font-mono text-slate-700">
                                    {run.rowsSkippedNullCursor.toLocaleString()}
                                  </td>
                                  <td className="py-1.5 pr-3 font-mono text-slate-600">
                                    {run.cursorBefore ?? "—"} → {run.cursorAfter ?? "—"}
                                  </td>
                                  <td className="max-w-xs break-words py-1.5 font-mono text-red-700">
                                    {run.errorSummary ?? "—"}
                                  </td>
                                </tr>
                              ))}
                            </tbody>
                          </table>
                        </div>
                      )}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
}
