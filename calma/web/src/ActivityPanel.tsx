import { useCallback, useEffect, useRef, useState } from "react";

import { listChanges, listRuns } from "./api";
import type {
  ActivityChangeDto,
  ActivityRunDto,
  ActivityTarget,
  ActivityTargetType,
  RunDefinitionDto,
} from "./api";
import { ErrorAlert, RunStatusBadge, toStructuredError } from "./SyncPipelinesPanel";
import type { StructuredError } from "./SyncPipelinesPanel";

const TARGET_LABELS: Record<ActivityTargetType, string> = {
  sync_pipeline: "Sync pipeline",
  dbt_project: "dbt project",
  connector: "Connector",
};

const ACTION_LABELS: Record<string, string> = {
  create: "Created",
  update: "Changed",
  delete: "Deleted",
  upload: "File uploaded",
  "table.toggle": "Table access changed",
  upload_bundle: "Bundle uploaded",
  import_artifacts: "Artifacts imported",
};

function actionLabel(action: string): string {
  const verb = action.slice(action.indexOf(".") + 1);
  return ACTION_LABELS[verb] ?? action;
}

function formatTime(iso: string): string {
  return new Date(iso).toLocaleString();
}

function formatDuration(run: ActivityRunDto): string {
  if (run.startedAt === null || run.finishedAt === null) {
    return "—";
  }
  const seconds = (Date.parse(run.finishedAt) - Date.parse(run.startedAt)) / 1000;
  return seconds < 60
    ? `${seconds.toFixed(1)} s`
    : `${Math.floor(seconds / 60)} min ${Math.round(seconds % 60)} s`;
}

/** `sourceTable` → `Source table`. */
function fieldLabel(field: string): string {
  const words = field.replace(/([A-Z])/g, " $1").toLowerCase();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

function formatValue(value: unknown): string {
  if (value === null || value === undefined || value === "") {
    return "—";
  }
  if (typeof value === "string") {
    return value;
  }
  if (Array.isArray(value)) {
    return value.map(formatValue).join(", ") || "—";
  }
  // An owner is stored as ID and name.
  if (typeof value === "object" && "name" in value && typeof value.name === "string") {
    return value.name;
  }
  return JSON.stringify(value);
}

function DeletedBadge(): React.JSX.Element {
  return (
    <span className="rounded-full bg-slate-200 px-2 py-0.5 text-xs font-semibold text-slate-700">
      Deleted
    </span>
  );
}

function FieldList({ fields }: { fields: [string, unknown][] }): React.JSX.Element {
  return (
    <dl className="grid grid-cols-1 gap-x-6 gap-y-1 text-xs sm:grid-cols-[max-content_minmax(0,1fr)]">
      {fields.map(([field, value]) => (
        <div key={field} className="contents">
          <dt className="text-slate-500">{fieldLabel(field)}</dt>
          <dd className="break-words font-mono text-slate-800">{formatValue(value)}</dd>
        </div>
      ))}
    </dl>
  );
}

function Definition({ definition }: { definition: RunDefinitionDto | null }): React.JSX.Element {
  if (definition === null) {
    return <p className="text-xs text-slate-500">Definition not recorded</p>;
  }
  const { source, target, settings } = definition;
  return (
    <FieldList
      fields={[
        ...(source === null
          ? []
          : [["source", `${source.connectorName} (${source.connectorType})`] as [string, unknown]]),
        ["target", `${target.connectorName} (${target.connectorType})`],
        ...Object.entries(settings),
      ]}
    />
  );
}

const summaryClass =
  "flex cursor-pointer flex-wrap items-center gap-x-3 gap-y-1 rounded-md px-3 py-2 text-sm text-slate-700 hover:bg-slate-50 focus-visible:outline-2 focus-visible:outline-indigo-600";
const headingClass = "text-xs font-semibold uppercase tracking-wide text-slate-600";

function RunItem({ run }: { run: ActivityRunDto }): React.JSX.Element {
  return (
    <details className="rounded-md border border-slate-200">
      <summary className={summaryClass}>
        <span className="font-semibold text-slate-900">{run.process.name}</span>
        {run.process.deleted && <DeletedBadge />}
        <RunStatusBadge status={run.status} />
        <span>
          {run.kind === "sync" ? "Sync" : "dbt"} run #{run.runSeq}
        </span>
        <span>{formatTime(run.startedAt ?? run.createdAt)}</span>
        <span>Duration {formatDuration(run)}</span>
        {run.sync !== null && (
          <span>
            {run.sync.rowsRead.toLocaleString()} rows read,{" "}
            {run.sync.rowsWritten.toLocaleString()} written
          </span>
        )}
        <span>by {run.startedBy.name}</span>
      </summary>
      <div className="flex flex-col gap-3 border-t border-slate-200 px-3 py-3">
        {run.error !== null && (
          <div>
            <h3 className={headingClass}>Error</h3>
            <p className="whitespace-pre-wrap break-words font-mono text-xs text-red-700">
              {run.error}
            </p>
          </div>
        )}
        <div>
          <h3 className={headingClass}>Result</h3>
          <FieldList
            fields={
              run.sync !== null
                ? [
                    ["cursorBefore", run.sync.cursorBefore],
                    ["cursorAfter", run.sync.cursorAfter],
                    ["bytesWritten", run.sync.bytesWritten],
                    [
                      "addedColumns",
                      run.sync.addedColumns.map((c) => `${c.name} ${c.type}`).join(", "),
                    ],
                  ]
                : Object.entries(run.dbt ?? {})
            }
          />
        </div>
        <div>
          <h3 className={headingClass}>Definition used</h3>
          <Definition definition={run.definition} />
        </div>
      </div>
    </details>
  );
}

function ChangeItem({ change }: { change: ActivityChangeDto }): React.JSX.Element {
  return (
    <details className="rounded-md border border-slate-200">
      <summary className={summaryClass}>
        <span className="font-semibold text-slate-900">{change.target.name}</span>
        {change.target.deleted && <DeletedBadge />}
        <span className="rounded-full bg-indigo-50 px-2 py-0.5 text-xs font-semibold text-indigo-800">
          {actionLabel(change.action)}
        </span>
        <span>{TARGET_LABELS[change.target.type]}</span>
        <span>{formatTime(change.at)}</span>
        <span>by {change.user?.name ?? "unknown user"}</span>
      </summary>
      <div className="flex flex-col gap-3 border-t border-slate-200 px-3 py-3">
        {change.passwordChanged && (
          <p className="text-xs text-slate-700">The password was changed.</p>
        )}
        {change.changes.length > 0 && (
          <div className="overflow-x-auto">
            <table className="w-full border-collapse text-left text-xs">
              <thead>
                <tr className="border-b border-slate-200 text-slate-500">
                  <th scope="col" className="py-1.5 pr-3 font-semibold">Field</th>
                  <th scope="col" className="py-1.5 pr-3 font-semibold">Before</th>
                  <th scope="col" className="py-1.5 font-semibold">After</th>
                </tr>
              </thead>
              <tbody>
                {change.changes.map((c) => (
                  <tr key={c.field} className="border-b border-slate-100 last:border-0">
                    <th scope="row" className="py-1.5 pr-3 font-medium text-slate-700">
                      {fieldLabel(c.field)}
                    </th>
                    <td className="break-words py-1.5 pr-3 font-mono text-slate-600">
                      {formatValue(c.before)}
                    </td>
                    <td className="break-words py-1.5 font-mono text-slate-900">
                      {formatValue(c.after)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        {change.definition !== null && <FieldList fields={Object.entries(change.definition)} />}
        {change.changes.length === 0 && change.definition === null && !change.passwordChanged && (
          <p className="text-xs text-slate-500">Details not recorded</p>
        )}
      </div>
    </details>
  );
}

type View = "runs" | "changes";

/** Everything that ran and everything that was changed (`Spec 01B FR-12`). */
export function ActivityPanel({
  target,
  onClearTarget,
}: {
  target: ActivityTarget | null;
  onClearTarget: () => void;
}): React.JSX.Element {
  const [view, setView] = useState<View>("runs");
  const [status, setStatus] = useState("");
  const [targetType, setTargetType] = useState("");
  const [runs, setRuns] = useState<ActivityRunDto[]>([]);
  const [changes, setChanges] = useState<ActivityChangeDto[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<StructuredError | null>(null);
  // Only the newest request may fill the list.
  const latest = useRef(0);

  const targetId = target?.id ?? "";
  const load = useCallback(
    async (cursor: string) => {
      const request = ++latest.current;
      setLoading(true);
      setError(null);
      const append = <T,>(items: T[]) => (old: T[]) => (cursor === "" ? items : [...old, ...items]);
      try {
        if (view === "runs") {
          const page = await listRuns({ processId: targetId, status, cursor });
          if (request !== latest.current) return;
          setRuns(append(page.items));
          setNextCursor(page.nextCursor);
        } else {
          const page = await listChanges({ targetId, targetType, cursor });
          if (request !== latest.current) return;
          setChanges(append(page.items));
          setNextCursor(page.nextCursor);
        }
      } catch (cause) {
        if (request === latest.current) setError(toStructuredError(cause));
      } finally {
        if (request === latest.current) setLoading(false);
      }
    },
    [view, targetId, status, targetType],
  );

  useEffect(() => {
    setRuns([]);
    setChanges([]);
    setNextCursor(null);
    void load("");
    return () => {
      latest.current++;
    };
  }, [load]);

  const count = view === "runs" ? runs.length : changes.length;
  const selectClass =
    "rounded-md border border-slate-300 bg-white px-2 py-1.5 text-sm text-slate-900 shadow-sm";
  const buttonClass =
    "rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-60";

  return (
    <section
      aria-labelledby="activity-heading"
      className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
    >
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <h2 id="activity-heading" className="text-base font-semibold text-slate-900">
          {target === null ? "Activity" : `Activity of ${target.name}`}
        </h2>
        <div className="flex flex-wrap items-center gap-2">
          {target !== null && (
            <button type="button" onClick={onClearTarget} className={buttonClass}>
              Show all activity
            </button>
          )}
          {(["runs", "changes"] as const).map((v) => (
            <button
              key={v}
              type="button"
              aria-pressed={view === v}
              onClick={() => setView(v)}
              className={
                view === v
                  ? "rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium text-white"
                  : buttonClass
              }
            >
              {v === "runs" ? "Runs" : "Changes"}
            </button>
          ))}
          {view === "runs" ? (
            <select
              aria-label="Run status"
              value={status}
              onChange={(e) => setStatus(e.target.value)}
              className={selectClass}
            >
              <option value="">All statuses</option>
              <option value="queued">queued</option>
              <option value="running">running</option>
              <option value="success">success</option>
              <option value="failed">failed</option>
              <option value="cancelled">cancelled</option>
              <option value="paused_schema_drift">paused_schema_drift</option>
            </select>
          ) : (
            target === null && (
              <select
                aria-label="Changed object"
                value={targetType}
                onChange={(e) => setTargetType(e.target.value)}
                className={selectClass}
              >
                <option value="">All objects</option>
                {Object.entries(TARGET_LABELS).map(([value, label]) => (
                  <option key={value} value={value}>
                    {label}
                  </option>
                ))}
              </select>
            )
          )}
          <button
            type="button"
            disabled={loading}
            onClick={() => {
              void load("");
            }}
            className={buttonClass}
          >
            Refresh
          </button>
        </div>
      </div>

      {error !== null && (
        <div className="mb-3">
          <ErrorAlert error={error} />
        </div>
      )}
      <p role="status" className="mb-2 text-xs text-slate-500">
        {loading
          ? "Loading…"
          : error === null && count === 0
            ? view === "runs"
              ? "No runs found."
              : "No changes found."
            : `${count} shown`}
      </p>
      <ul className="flex flex-col gap-2">
        {view === "runs"
          ? runs.map((run) => (
              <li key={run.id}>
                <RunItem run={run} />
              </li>
            ))
          : changes.map((change) => (
              <li key={change.id}>
                <ChangeItem change={change} />
              </li>
            ))}
      </ul>
      {nextCursor !== null && (
        <button
          type="button"
          disabled={loading}
          onClick={() => {
            void load(nextCursor);
          }}
          className={`mt-3 ${buttonClass}`}
        >
          Load more
        </button>
      )}
    </section>
  );
}
