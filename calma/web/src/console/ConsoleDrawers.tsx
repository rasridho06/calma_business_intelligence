// History drawer, Saved Queries drawer, and Save dialog for Query Console
// (Spec 04 QC-2: FR-15, FR-17, FR-18, FR-19, NFR-5).
import { useCallback, useEffect, useRef, useState } from "react";
import type { FormEvent } from "react";

import {
  ApiError,
  createSavedQuery,
  deleteSavedQuery,
  listQueryHistory,
  listSavedQueries,
  updateSavedQuery,
} from "../api";
import type { ConnectorDto, QueryHistoryEntryDto, SavedQueryDto } from "../api";

const control = "rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-sm text-slate-900";
const btn = "rounded-md border border-slate-300 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50";

const STATUS_BADGE: Record<string, string> = {
  success: "bg-green-100 text-green-800",
  failed: "bg-red-100 text-red-800",
  rejected: "bg-amber-100 text-amber-800",
  abandoned: "bg-slate-200 text-slate-700",
};

function connectorName(connectors: ConnectorDto[], id: string | null): string {
  if (id === null) {
    return "No connector";
  }
  return connectors.find((c) => c.id === id)?.name ?? "Deleted connector";
}

function errorText(cause: unknown): string {
  if (cause instanceof ApiError) {
    return cause.message;
  }
  return cause instanceof Error ? cause.message : "Request failed.";
}

function ReplaceDraftAlert({
  message,
  onReplace,
  onKeep,
}: {
  message: string;
  onReplace: () => void;
  onKeep: () => void;
}): React.JSX.Element {
  return (
    <div role="alert" className="rounded border border-amber-200 bg-amber-50 p-2 text-amber-900">
      <p>{message}</p>
      <div className="mt-2 flex gap-2">
        <button
          type="button"
          onClick={onReplace}
          className="rounded bg-indigo-600 px-2.5 py-1 text-xs font-semibold text-white hover:bg-indigo-700"
        >
          Replace draft
        </button>
        <button type="button" onClick={onKeep} className={btn}>
          Keep draft
        </button>
      </div>
    </div>
  );
}

export function HistoryDrawer({
  connectors,
  userId,
  isAdmin,
  hasUnsavedDraft,
  onLoad,
  onClose,
}: {
  connectors: ConnectorDto[];
  userId: string;
  isAdmin: boolean;
  hasUnsavedDraft: (sql: string, connectorId: string | null) => boolean;
  onLoad: (sql: string, connectorId: string | null) => void;
  onClose: () => void;
}): React.JSX.Element {
  const [connectorFilter, setConnectorFilter] = useState("");
  const [statusFilter, setStatusFilter] = useState("");
  const [items, setItems] = useState<QueryHistoryEntryDto[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState<QueryHistoryEntryDto | null>(null);
  const reqSeq = useRef(0);
  const closeBtnRef = useRef<HTMLButtonElement>(null);

  const fetchPage = useCallback(
    async (cursor?: string) => {
      const seq = ++reqSeq.current;
      setLoading(true);
      setError(null);
      if (!cursor) {
        setItems([]);
        setNextCursor(null);
      }
      try {
        const page = await listQueryHistory({
          ...(connectorFilter ? { connectorId: connectorFilter } : {}),
          ...(statusFilter ? { status: statusFilter } : {}),
          ...(cursor ? { cursor } : {}),
          limit: 50,
        });
        if (seq !== reqSeq.current) {
          return;
        }
        setItems((prev) => (cursor ? [...prev, ...page.items] : page.items));
        setNextCursor(page.nextCursor);
      } catch (cause) {
        if (seq !== reqSeq.current) {
          return;
        }
        setError(errorText(cause));
      } finally {
        if (seq === reqSeq.current) {
          setLoading(false);
        }
      }
    },
    [connectorFilter, statusFilter],
  );

  useEffect(() => {
    void fetchPage();
    return () => {
      reqSeq.current += 1;
    };
  }, [fetchPage]);

  function pick(entry: QueryHistoryEntryDto): void {
    if (hasUnsavedDraft(entry.sql, entry.connectorId)) {
      setPending(entry);
      return;
    }
    onLoad(entry.sql, entry.connectorId);
  }

  return (
    <aside
      aria-label="Query history"
      tabIndex={-1}
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          onClose();
        }
      }}
      className="flex flex-col gap-3 rounded-md border border-slate-200 bg-slate-50 p-3 text-xs"
    >
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-sm font-semibold text-slate-900">History</h3>
        <button ref={closeBtnRef} type="button" onClick={onClose} className={btn}>
          Close
        </button>
      </div>

      <div className="flex flex-wrap gap-2">
        <select
          aria-label="Filter history by connector"
          value={connectorFilter}
          onChange={(e) => setConnectorFilter(e.target.value)}
          className={control}
        >
          <option value="">All connectors</option>
          {connectors.map((c) => (
            <option key={c.id} value={c.id}>
              {c.name}
            </option>
          ))}
        </select>
        <select
          aria-label="Filter history by status"
          value={statusFilter}
          onChange={(e) => setStatusFilter(e.target.value)}
          className={control}
        >
          <option value="">All statuses</option>
          <option value="success">success</option>
          <option value="failed">failed</option>
          <option value="rejected">rejected</option>
          <option value="abandoned">abandoned</option>
        </select>
        <button type="button" onClick={() => void fetchPage()} disabled={loading} className={btn}>
          Refresh
        </button>
      </div>

      {pending !== null && (
        <ReplaceDraftAlert
          message="Replace your current draft with this query? It will not run automatically."
          onReplace={() => {
            onLoad(pending.sql, pending.connectorId);
            setPending(null);
          }}
          onKeep={() => {
            setPending(null);
            closeBtnRef.current?.focus();
          }}
        />
      )}

      {error !== null && (
        <p role="alert" className="rounded border border-red-200 bg-red-50 p-2 text-red-800">
          {error}
        </p>
      )}

      {!loading && items.length === 0 && error === null && (
        <p className="text-slate-500">No history entries match this filter.</p>
      )}

      <ul className="flex max-h-72 flex-col gap-2 overflow-auto">
        {items.map((entry) => (
          <li key={entry.id}>
            <button
              type="button"
              onClick={() => pick(entry)}
              className="flex w-full flex-col gap-1 rounded border border-slate-200 bg-white p-2 text-left hover:border-indigo-300 hover:bg-indigo-50/40"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className={`rounded px-1.5 py-0.5 font-semibold ${STATUS_BADGE[entry.status] ?? "bg-slate-100 text-slate-700"}`}>
                  {entry.status}
                </span>
                <span className="text-slate-500">
                  {connectorName(connectors, entry.connectorId)}
                  {isAdmin || entry.userId !== userId
                    ? ` · ${entry.userId === userId ? "you" : entry.userId}`
                    : ""}
                  {` · ${entry.elapsedMs} ms`}
                  {entry.rowCount !== null ? ` · ${entry.rowCount.toLocaleString("en-US")} row(s)` : ""}
                  {entry.truncated ? " (truncated)" : ""}
                </span>
              </div>
              <pre className="truncate font-mono text-[11px] text-slate-800">{entry.sql}</pre>
              <div className="flex flex-wrap justify-between gap-2 text-[11px] text-slate-500">
                <span>{entry.errorCode ?? ""}</span>
                <span>{new Date(entry.startedAt).toLocaleString()}</span>
              </div>
            </button>
          </li>
        ))}
      </ul>

      {loading && <p className="text-slate-500">Loading history…</p>}
      {!loading && nextCursor !== null && (
        <button type="button" onClick={() => void fetchPage(nextCursor)} className={btn}>
          Load more
        </button>
      )}
    </aside>
  );
}

export function SavedQueriesDrawer({
  connectors,
  userId,
  isAdmin,
  refreshKey,
  hasUnsavedDraft,
  onOpen,
  onDeleted,
  onClose,
}: {
  connectors: ConnectorDto[];
  userId: string;
  isAdmin: boolean;
  refreshKey: number;
  hasUnsavedDraft: (sql: string, connectorId: string | null) => boolean;
  onOpen: (saved: SavedQueryDto) => void;
  onDeleted: (id: string) => void;
  onClose: () => void;
}): React.JSX.Element {
  const [items, setItems] = useState<SavedQueryDto[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [pendingOpen, setPendingOpen] = useState<SavedQueryDto | null>(null);
  const [pendingDelete, setPendingDelete] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const reqSeq = useRef(0);
  const closeBtnRef = useRef<HTMLButtonElement>(null);

  const load = useCallback(async () => {
    const seq = ++reqSeq.current;
    setLoading(true);
    setError(null);
    try {
      const next = await listSavedQueries();
      if (seq === reqSeq.current) {
        setItems(next);
      }
    } catch (cause) {
      if (seq === reqSeq.current) {
        setError(errorText(cause));
      }
    } finally {
      if (seq === reqSeq.current) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    void load();
    return () => {
      reqSeq.current += 1;
    };
  }, [load, refreshKey]);

  async function remove(id: string): Promise<void> {
    if (deletingId !== null) {
      return;
    }
    setDeletingId(id);
    setError(null);
    try {
      await deleteSavedQuery(id);
      setItems((prev) => prev.filter((item) => item.id !== id));
      setPendingDelete(null);
      onDeleted(id);
      closeBtnRef.current?.focus();
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setDeletingId(null);
    }
  }

  return (
    <aside
      aria-label="Saved queries"
      tabIndex={-1}
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.stopPropagation();
          onClose();
        }
      }}
      className="flex flex-col gap-3 rounded-md border border-slate-200 bg-slate-50 p-3 text-xs"
    >
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-sm font-semibold text-slate-900">Saved queries</h3>
        <div className="flex gap-2">
          <button type="button" onClick={() => void load()} disabled={loading} className={btn}>
            Refresh
          </button>
          <button ref={closeBtnRef} type="button" onClick={onClose} className={btn}>
            Close
          </button>
        </div>
      </div>

      {pendingOpen !== null && (
        <ReplaceDraftAlert
          message={`Replace your current draft with “${pendingOpen.name}”? It will not run automatically.`}
          onReplace={() => {
            onOpen(pendingOpen);
            setPendingOpen(null);
          }}
          onKeep={() => {
            setPendingOpen(null);
            closeBtnRef.current?.focus();
          }}
        />
      )}

      {error !== null && (
        <p role="alert" className="rounded border border-red-200 bg-red-50 p-2 text-red-800">
          {error}
        </p>
      )}

      {!loading && items.length === 0 && error === null && (
        <p className="text-slate-500">No saved queries yet. Press Ctrl+S or click Save.</p>
      )}

      <ul className="flex max-h-72 flex-col gap-2 overflow-auto">
        {items.map((item) => {
          const canManage = isAdmin || item.ownerId === userId;
          return (
            <li key={item.id} className="rounded border border-slate-200 bg-white p-2">
              <div className="flex items-start justify-between gap-2">
                <div className="min-w-0 flex-1">
                  <div className="font-semibold text-slate-900">{item.name}</div>
                  {item.description !== "" && <p className="text-slate-600">{item.description}</p>}
                  <pre className="mt-1 truncate font-mono text-[11px] text-slate-700">{item.sql}</pre>
                  <div className="mt-1 text-[11px] text-slate-500">
                    {connectorName(connectors, item.connectorId)} · v{item.version}
                    {item.ownerId === userId ? " · yours" : ""}
                  </div>
                </div>
                <div className="flex shrink-0 gap-1">
                  <button
                    type="button"
                    onClick={() =>
                      hasUnsavedDraft(item.sql, item.connectorId) ? setPendingOpen(item) : onOpen(item)
                    }
                    className={btn}
                  >
                    Open
                  </button>
                  {canManage && pendingDelete !== item.id && (
                    <button
                      type="button"
                      onClick={() => setPendingDelete(item.id)}
                      className="rounded-md border border-red-200 bg-white px-2.5 py-1 text-xs font-medium text-red-700 hover:bg-red-50"
                    >
                      Delete
                    </button>
                  )}
                  {canManage && pendingDelete === item.id && (
                    <>
                      <button
                        type="button"
                        disabled={deletingId === item.id}
                        onClick={() => void remove(item.id)}
                        className="rounded-md bg-red-600 px-2.5 py-1 text-xs font-semibold text-white hover:bg-red-700 disabled:opacity-60"
                      >
                        {deletingId === item.id ? "Deleting…" : "Confirm delete"}
                      </button>
                      <button
                        type="button"
                        disabled={deletingId === item.id}
                        onClick={() => setPendingDelete(null)}
                        className={btn}
                      >
                        Cancel
                      </button>
                    </>
                  )}
                </div>
              </div>
            </li>
          );
        })}
      </ul>

      {loading && <p className="text-slate-500">Loading saved queries…</p>}
    </aside>
  );
}

export function SaveQueryDialog({
  sql,
  connectorId,
  connectors,
  existing,
  canUpdateExisting,
  onSaved,
  onClose,
}: {
  sql: string;
  connectorId: string | null;
  connectors: ConnectorDto[];
  existing: SavedQueryDto | null;
  canUpdateExisting: boolean;
  onSaved: (saved: SavedQueryDto) => void;
  onClose: () => void;
}): React.JSX.Element {
  const ref = useRef<HTMLDialogElement>(null);
  const [name, setName] = useState(() => existing?.name ?? "");
  const [description, setDescription] = useState(() => existing?.description ?? "");
  const [targetConnector, setTargetConnector] = useState<string>(() => {
    const initial = existing !== null ? existing.connectorId : connectorId;
    return initial !== null && connectors.some((c) => c.id === initial) ? initial : "";
  });
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const dialog = ref.current;
    if (dialog !== null && !dialog.open) {
      dialog.showModal();
    }
  }, []);

  async function submit(mode: "create" | "update"): Promise<void> {
    if (name.trim() === "") {
      setError("Name is required.");
      return;
    }
    if (sql.trim() === "") {
      setError("SQL query must not be empty.");
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const payload = {
        name: name.trim(),
        description,
        connectorId: targetConnector === "" ? null : targetConnector,
        sql,
      };
      const saved =
        mode === "update" && existing !== null
          ? await updateSavedQuery(existing.id, { ...payload, version: existing.version })
          : await createSavedQuery(payload);
      onSaved(saved);
    } catch (cause) {
      setError(errorText(cause));
    } finally {
      setSaving(false);
    }
  }

  function onSubmit(event: FormEvent): void {
    event.preventDefault();
    void submit(existing !== null && canUpdateExisting ? "update" : "create");
  }

  return (
    <dialog
      ref={ref}
      aria-label="Save query"
      onCancel={(e) => {
        e.preventDefault();
        if (!saving) {
          onClose();
        }
      }}
      className="m-auto w-[32rem] max-w-full rounded-lg p-5 shadow-xl backdrop:bg-slate-900/40"
    >
      <form onSubmit={onSubmit} className="flex flex-col gap-3 text-sm">
        <h3 className="text-base font-semibold text-slate-900">
          {existing !== null && canUpdateExisting ? `Update “${existing.name}” (v${existing.version})` : "Save query"}
        </h3>
        <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
          Name
          <input
            type="text"
            required
            maxLength={120}
            value={name}
            onChange={(e) => setName(e.target.value)}
            className={control}
          />
        </label>
        <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
          Description (optional)
          <textarea
            rows={2}
            maxLength={2000}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className={control}
          />
        </label>
        <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
          Connector
          <select
            value={targetConnector}
            onChange={(e) => setTargetConnector(e.target.value)}
            className={control}
          >
            <option value="">No connector</option>
            {connectors.map((c) => (
              <option key={c.id} value={c.id}>
                {c.name} ({c.type})
              </option>
            ))}
          </select>
        </label>
        <pre className="max-h-28 overflow-auto rounded bg-slate-900 p-2 font-mono text-xs text-slate-100">{sql}</pre>
        {error !== null && (
          <p role="alert" className="rounded border border-red-200 bg-red-50 px-2.5 py-1.5 text-xs text-red-800">
            {error}
          </p>
        )}
        <div className="flex flex-wrap items-center justify-end gap-2 pt-1">
          <button type="button" onClick={onClose} disabled={saving} className={btn}>
            Cancel
          </button>
          {existing !== null && canUpdateExisting && (
            <button
              type="button"
              onClick={() => void submit("create")}
              disabled={saving}
              className={btn}
            >
              Save as new
            </button>
          )}
          <button
            type="submit"
            disabled={saving}
            className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-60"
          >
            {saving ? "Saving…" : existing !== null && canUpdateExisting ? "Update" : "Save"}
          </button>
        </div>
      </form>
    </dialog>
  );
}
