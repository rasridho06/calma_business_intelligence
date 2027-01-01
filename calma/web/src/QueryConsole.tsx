// Query Console: guarded read-only SQL with a schema browser (Spec 04, QC-1).
// Loaded lazily by `App.tsx`, so the editor is not in the initial bundle.
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { ApiError, executeQuery } from "./api";
import type { ConnectorDto, QueryExecuteResponse } from "./api";
import { loadDraft, ROW_LIMITS, saveDraft, TIMEOUT_SECONDS } from "./console/draft.ts";
import { ResultGrid } from "./console/ResultGrid";
import { SchemaBrowser } from "./console/SchemaBrowser";
import { SqlEditor } from "./console/SqlEditor";
import type { SqlEditorHandle } from "./console/SqlEditor";
import { completionConfig, dialectFor, errorOffset, runTarget, tableReference } from "./console/sqlText.ts";

type RunState =
  | { kind: "idle" }
  | { kind: "running"; isSelection: boolean; startedAt: number; timeoutSeconds: number }
  | { kind: "done"; result: QueryExecuteResponse; limit: number; run: number }
  | { kind: "error"; code: string; message: string; position: string | null }
  | { kind: "cancelled"; timeoutSeconds: number };

const control = "rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-sm text-slate-900";
const NETWORK_ERROR = "NETWORK_ERROR";

function Elapsed({ since }: { since: number }): React.JSX.Element {
  const [now, setNow] = useState(since);
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, []);
  const seconds = Math.max(0, Math.round((now - since) / 1_000));
  return <>{`${String(Math.floor(seconds / 60)).padStart(2, "0")}:${String(seconds % 60).padStart(2, "0")}`}</>;
}

export function QueryConsole({
  connectors,
  loading,
  userId,
  isAdmin,
  onSessionExpired,
}: {
  connectors: ConnectorDto[];
  loading: boolean;
  userId: string;
  isAdmin: boolean;
  onSessionExpired: () => void;
}): React.JSX.Element {
  const connected = connectors.filter((c) => c.status === "connected");
  const [draft, setDraft] = useState(() => loadDraft(userId));
  const [kept, setKept] = useState(true);
  const [state, setState] = useState<RunState>({ kind: "idle" });
  const [hasSelection, setHasSelection] = useState(false);

  // The stored connector is not replaced when it is gone, so its text is not
  // run against another source by accident (EC-1).
  const draftKey = draft.connectorId || (connected[0]?.id ?? "");
  const selected = connected.find((c) => c.id === draftKey);
  const text = draft.sql[draftKey] ?? "";
  const dialect = dialectFor(selected?.type ?? "");
  const completion = useMemo(
    () =>
      completionConfig(
        selected?.tables ?? [],
        selected ?? { type: "", database: null, schema: null },
        isAdmin,
      ),
    [selected, isAdmin],
  );

  const editor = useRef<SqlEditorHandle>(null);
  const running = useRef<AbortController | null>(null);
  const latestText = useRef(text);
  latestText.current = text;
  const runs = useRef(0);

  useEffect(() => setKept(saveDraft(userId, draft)), [userId, draft]);
  // Leaving the console stops waiting for the answer.
  useEffect(() => () => running.current?.abort(), []);

  const setText = (value: string): void => {
    setDraft((d) => ({ ...d, connectorId: draftKey, sql: { ...d.sql, [draftKey]: value } }));
    // The editor drops its mark on any change, so the message must not point to it.
    setState((s) => (s.kind === "error" && s.position !== null ? { ...s, position: null } : s));
  };
  const insert = useCallback((value: string) => editor.current?.insert(value), []);

  function selectConnector(id: string): void {
    running.current?.abort();
    running.current = null;
    setState({ kind: "idle" });
    setHasSelection(false);
    setDraft((d) => ({ ...d, connectorId: id, sql: { ...d.sql, [id]: d.sql[id] ?? text } }));
  }

  async function run(): Promise<void> {
    if (running.current !== null || selected === undefined || editor.current === null) {
      return;
    }
    const { from, to } = editor.current.selection();
    const target = runTarget(text, from, to, dialect);
    if (target === null) {
      return;
    }
    const controller = new AbortController();
    running.current = controller;
    const limit = draft.maxRows;
    const timeoutSeconds = draft.timeoutSeconds;
    setState({ kind: "running", isSelection: target.isSelection, startedAt: Date.now(), timeoutSeconds });
    try {
      const result = await executeQuery(
        { connectorId: selected.id, sql: target.text, maxRows: limit, timeoutMs: timeoutSeconds * 1_000 },
        controller.signal,
      );
      if (running.current === controller) {
        setState({ kind: "done", result, limit, run: ++runs.current });
      }
    } catch (cause) {
      if (running.current !== controller) {
        return;
      }
      if (cause instanceof ApiError && cause.status === 401) {
        onSessionExpired();
        return;
      }
      if (!(cause instanceof ApiError)) {
        setState({ kind: "error", code: NETWORK_ERROR, message: "The server could not be reached.", position: null });
        return;
      }
      let position: string | null = null;
      const offset = errorOffset(cause.message, target.text);
      // Mark only when the text is still the one that was sent.
      if (offset !== null && latestText.current === text) {
        const at = target.from + offset;
        editor.current?.markError(at);
        const before = text.slice(0, at).split("\n");
        position = `line ${before.length}, column ${Array.from(before[before.length - 1] ?? "").length + 1}`;
      }
      setState({ kind: "error", code: cause.code, message: cause.message, position });
    } finally {
      if (running.current === controller) {
        running.current = null;
      }
    }
  }

  function cancel(timeoutSeconds: number): void {
    running.current?.abort();
    running.current = null;
    setState({ kind: "cancelled", timeoutSeconds });
  }

  if (connected.length === 0) {
    return (
      <section className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
        <h2 className="text-base font-semibold text-slate-900">Read-only SQL Query Console</h2>
        <p className="mt-3 rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800">
          {loading
            ? "Loading connectors…"
            : "No connected connectors available. Test a PostgreSQL/ClickHouse connector or upload a CSV/Parquet dataset in the Connectors tab first."}
        </p>
      </section>
    );
  }

  const example = selected?.tables.find((t) => isAdmin || t.isQueryable);
  const exampleSql = example && selected ? `SELECT *\nFROM ${tableReference(example, selected)}\nLIMIT 10` : "SELECT 1 AS ok";

  return (
    <section className="flex flex-col gap-4 rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
      <div>
        <h2 className="text-base font-semibold text-slate-900">Read-only SQL Query Console</h2>
        <p id="sql-editor-help" className="text-xs text-slate-500">
          Ctrl+Enter runs the selection, or the statement at the cursor. Tab indents; press Esc then Tab to leave the
          editor.
        </p>
      </div>

      <div className="flex flex-col gap-4 md:flex-row">
        {selected !== undefined && (
          <SchemaBrowser
            key={selected.id}
            tables={selected.tables}
            connector={selected}
            isAdmin={isAdmin}
            onInsert={insert}
          />
        )}

        <div className="flex min-w-0 flex-1 flex-col gap-3">
          <div className="flex flex-wrap items-center gap-2">
            <select
              aria-label="Connector"
              value={selected?.id ?? ""}
              onChange={(e) => selectConnector(e.target.value)}
              className={control}
            >
              {selected === undefined && <option value="">Choose a connector…</option>}
              {connected.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.name} ({c.type})
                </option>
              ))}
            </select>
            <span className="flex-1" />
            <select
              aria-label="Row limit"
              value={draft.maxRows}
              onChange={(e) => setDraft((d) => ({ ...d, maxRows: Number(e.target.value) }))}
              className={control}
            >
              {ROW_LIMITS.map((limit) => (
                <option key={limit} value={limit}>
                  Limit {limit.toLocaleString("en-US")}
                </option>
              ))}
            </select>
            <details className="relative">
              <summary className={`${control} cursor-pointer list-none`}>Options ▾</summary>
              <div className="absolute right-0 z-10 mt-1 w-64 rounded-md border border-slate-300 bg-white p-3 text-xs text-slate-700 shadow-lg">
                <label className="flex flex-col gap-1 font-medium">
                  Timeout (seconds)
                  <select
                    value={draft.timeoutSeconds}
                    onChange={(e) => setDraft((d) => ({ ...d, timeoutSeconds: Number(e.target.value) }))}
                    className={control}
                  >
                    {TIMEOUT_SECONDS.map((seconds) => (
                      <option key={seconds} value={seconds}>
                        {seconds} s
                      </option>
                    ))}
                  </select>
                </label>
                <p className="mt-2 text-slate-500">The server may enforce a lower limit.</p>
              </div>
            </details>
            {state.kind === "running" ? (
              <button
                type="button"
                onClick={() => cancel(state.timeoutSeconds)}
                className="rounded-md border border-red-300 bg-white px-4 py-1.5 text-sm font-semibold text-red-700 hover:bg-red-50"
              >
                Cancel
              </button>
            ) : (
              <button
                type="button"
                onClick={() => void run()}
                disabled={selected === undefined || text.trim() === ""}
                className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-semibold text-white shadow-sm hover:bg-indigo-700 disabled:opacity-60"
              >
                {hasSelection ? "Run selection" : "Run"}
              </button>
            )}
          </div>

          {selected === undefined && (
            <p className="rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800">
              The connector of this draft is not connected. Choose another connector; your text is kept.
            </p>
          )}
          {!kept && (
            <p className="text-xs text-amber-800">Your draft will not be kept: browser storage is unavailable.</p>
          )}

          <SqlEditor
            key={draftKey}
            ref={editor}
            value={text}
            dialect={dialect}
            completion={completion}
            onChange={setText}
            onSelection={setHasSelection}
            onRun={() => void run()}
          />

          {state.kind === "idle" && (
            <div className="flex flex-col items-center gap-2 rounded-md border border-dashed border-slate-300 p-8 text-center text-sm text-slate-600">
              <p>Nothing has run yet.</p>
              {text.trim() === "" && (
                <>
                  <pre className="rounded bg-slate-50 px-3 py-2 text-left font-mono text-xs text-slate-800">{exampleSql}</pre>
                  <button type="button" onClick={() => insert(exampleSql)} className={control}>
                    Use this example
                  </button>
                </>
              )}
            </div>
          )}

          {state.kind === "running" && (
            <div role="status" className="rounded-md border border-dashed border-slate-300 p-8 text-center text-sm">
              <p className="font-semibold text-slate-900">
                {state.isSelection ? "Running selection…" : "Running…"} <Elapsed since={state.startedAt} />
              </p>
              <p className="mt-1 text-slate-500">
                Cancel stops waiting. The database stops the query after {state.timeoutSeconds} s at the latest.
              </p>
            </div>
          )}

          {state.kind === "cancelled" && (
            <div role="status" className="rounded-md border border-slate-200 bg-slate-50 p-4 text-sm text-slate-700">
              <strong>Cancelled.</strong> Calma stopped waiting. The database stops the query after{" "}
              {state.timeoutSeconds} s at the latest.
            </div>
          )}

          {state.kind === "error" && (
            <div
              role="alert"
              aria-live="assertive"
              className="rounded-md border border-red-200 bg-red-50 px-3.5 py-2.5 text-sm text-red-800"
            >
              <span className="mr-2 rounded bg-red-100 px-1.5 py-0.5 font-mono text-xs font-semibold text-red-900">
                {state.code}
              </span>
              <span className="break-words">{state.message}</span>
              {state.position !== null && <p className="mt-1 font-semibold">Marked at {state.position}.</p>}
              {state.code === "BYTE_LIMIT_EXCEEDED" && (
                <p className="mt-1">Select fewer columns or use a smaller row limit.</p>
              )}
              {state.code === NETWORK_ERROR && (
                <button type="button" onClick={() => void run()} className={`mt-2 block ${control}`}>
                  Run again
                </button>
              )}
            </div>
          )}

          {state.kind === "done" && (
            <>
              {state.result.truncated && (
                <p className="rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800">
                  Showing the first <strong>{state.result.rowCount.toLocaleString("en-US")}</strong> rows. More rows
                  exist.
                  {state.result.rowCount < state.limit &&
                    ` A server limit cut this result below the ${state.limit.toLocaleString("en-US")} you chose.`}
                </p>
              )}
              <div role="status" className="flex flex-wrap items-center gap-3 text-xs text-slate-600">
                <span
                  className={`rounded px-2 py-0.5 font-semibold ${
                    state.result.truncated ? "bg-amber-100 text-amber-800" : "bg-green-100 text-green-800"
                  }`}
                >
                  {state.result.truncated ? "Truncated" : "Success"}
                </span>
                <span>
                  <strong>{state.result.rowCount.toLocaleString("en-US")}</strong> row(s)
                </span>
                <span>{state.result.elapsedMs} ms</span>
              </div>
              {state.result.rowCount === 0 && (
                <p className="text-sm text-slate-600">The query ran and returned no rows.</p>
              )}
              <ResultGrid key={state.run} result={state.result} />
            </>
          )}
        </div>
      </div>
    </section>
  );
}
