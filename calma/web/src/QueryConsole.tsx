import { useState } from "react";
import type { FormEvent, KeyboardEvent } from "react";

import { ApiError, executeQuery } from "./api";
import type { ConnectorDto, QueryExecuteResponse } from "./api";

function formatCell(value: unknown): string {
  if (value === null || value === undefined) {
    return "NULL";
  }
  if (typeof value === "object") {
    return JSON.stringify(value);
  }
  return String(value);
}

export function QueryConsole({
  connectors,
}: {
  connectors: ConnectorDto[];
}): React.JSX.Element {
  const connected = connectors.filter((c) => c.status === "connected");
  const [selectedId, setSelectedId] = useState<string>("");
  const effectiveConnectorId =
    selectedId && connected.some((c) => c.id === selectedId)
      ? selectedId
      : (connected[0]?.id ?? "");

  const [sql, setSql] = useState("SELECT 1 AS ok");
  const [maxRows, setMaxRows] = useState("1000");
  const [timeoutMs, setTimeoutMs] = useState("30000");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ code: string; message: string } | null>(null);
  const [result, setResult] = useState<QueryExecuteResponse | null>(null);

  async function runQuery(): Promise<void> {
    if (!effectiveConnectorId) {
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const parsedRows = Number.parseInt(maxRows, 10);
      const parsedTimeout = Number.parseInt(timeoutMs, 10);
      const response = await executeQuery({
        connectorId: effectiveConnectorId,
        sql,
        maxRows: Number.isFinite(parsedRows) && parsedRows > 0 ? parsedRows : undefined,
        timeoutMs: Number.isFinite(parsedTimeout) && parsedTimeout > 0 ? parsedTimeout : undefined,
      });
      setResult(response);
    } catch (cause) {
      setResult(null);
      if (cause instanceof ApiError) {
        setError({ code: cause.code, message: cause.message });
      } else if (cause instanceof Error) {
        setError({ code: "ERROR", message: cause.message });
      } else {
        setError({ code: "ERROR", message: "unexpected error" });
      }
    } finally {
      setBusy(false);
    }
  }

  function onSubmit(event: FormEvent<HTMLFormElement>): void {
    event.preventDefault();
    void runQuery();
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>): void {
    if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
      event.preventDefault();
      void runQuery();
    }
  }

  return (
    <section className="flex flex-col gap-4 rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="text-base font-semibold text-slate-900">Read-only SQL Query Console</h2>
          <p className="text-xs text-slate-500">
            Statements are verified by the fail-closed SQL AST guard before execution. Press
            Ctrl+Enter to run.
          </p>
        </div>
      </div>

      {connected.length === 0 ? (
        <p className="rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800">
          No connected connectors available. Test a PostgreSQL/ClickHouse connector or upload a
          CSV/Parquet dataset in the Connectors tab first.
        </p>
      ) : (
        <form className="flex flex-col gap-3" onSubmit={onSubmit}>
          <div className="flex flex-wrap items-end gap-3">
            <label className="flex min-w-60 flex-1 flex-col gap-1 text-xs font-medium text-slate-700">
              Connector
              <select
                value={effectiveConnectorId}
                onChange={(e) => setSelectedId(e.target.value)}
                className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm text-slate-900"
              >
                {connected.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.name} ({c.type})
                  </option>
                ))}
              </select>
            </label>
            <label className="flex w-32 flex-col gap-1 text-xs font-medium text-slate-700">
              Max rows (≤ 50,000)
              <input
                type="number"
                min={1}
                max={50000}
                value={maxRows}
                onChange={(e) => setMaxRows(e.target.value)}
                className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-sm text-slate-900"
              />
            </label>
            <label className="flex w-36 flex-col gap-1 text-xs font-medium text-slate-700">
              Timeout ms (≤ 60,000)
              <input
                type="number"
                min={100}
                max={60000}
                value={timeoutMs}
                onChange={(e) => setTimeoutMs(e.target.value)}
                className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-sm text-slate-900"
              />
            </label>
            <button
              type="submit"
              disabled={busy}
              className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-semibold text-white shadow-sm hover:bg-indigo-700 disabled:opacity-60"
            >
              {busy ? "Running…" : "Run query"}
            </button>
          </div>

          <textarea
            rows={6}
            value={sql}
            onChange={(e) => setSql(e.target.value)}
            onKeyDown={onKeyDown}
            spellCheck={false}
            aria-label="SQL query"
            className="w-full rounded-md border border-slate-300 bg-slate-950 p-3 font-mono text-sm text-slate-100 outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200"
          />
        </form>
      )}

      {error !== null && (
        <div
          role="alert"
          aria-live="assertive"
          className="rounded-md border border-red-200 bg-red-50 px-3.5 py-2.5 text-sm text-red-800"
        >
          <span className="mr-2 rounded bg-red-100 px-1.5 py-0.5 font-mono text-xs font-semibold text-red-900">
            {error.code}
          </span>
          <span>{error.message}</span>
        </div>
      )}

      {result !== null && (
        <div className="flex flex-col gap-2">
          <div className="flex flex-wrap items-center gap-3 text-xs text-slate-600">
            <span>
              <strong>{result.rowCount.toLocaleString()}</strong> row(s)
            </span>
            <span>·</span>
            <span>
              <strong>{result.elapsedMs}</strong> ms
            </span>
            {result.truncated && (
              <span className="rounded bg-amber-100 px-2 py-0.5 font-medium text-amber-800">
                Truncated at row limit
              </span>
            )}
          </div>

          <div className="max-h-96 overflow-auto rounded-md border border-slate-200">
            <table className="w-full border-collapse text-left text-xs">
              <thead className="sticky top-0 bg-slate-50">
                <tr className="border-b border-slate-200">
                  {result.columns.map((col, idx) => (
                    <th key={`${col.name}-${idx}`} className="px-3 py-2 font-semibold text-slate-800">
                      <div>{col.name}</div>
                      <div className="font-mono text-[10px] font-normal text-slate-500">
                        {col.arrowType}
                      </div>
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {result.rows.map((row, rowIdx) => (
                  <tr key={rowIdx} className="border-b border-slate-100 last:border-0">
                    {row.map((cell, colIdx) => (
                      <td
                        key={colIdx}
                        className={`whitespace-nowrap px-3 py-1.5 font-mono ${
                          cell === null ? "italic text-slate-400" : "text-slate-800"
                        }`}
                      >
                        {formatCell(cell)}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </section>
  );
}
