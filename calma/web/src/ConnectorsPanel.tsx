import { useState } from "react";
import type { FormEvent } from "react";

import {
  ApiError,
  createConnector,
  deleteConnector,
  testConnector,
  toggleTableQueryable,
  uploadConnectorFile,
} from "./api";
import type { ConnectorDto, ConnectorType, UserDto } from "./api";

function errorMessage(error: unknown): string {
  if (error instanceof ApiError) {
    return `[${error.code}] ${error.message}`;
  }
  if (error instanceof Error) {
    return error.message;
  }
  return "an unexpected error occurred";
}

function StatusBadge({ status }: { status: string }): React.JSX.Element {
  const palette: Record<string, string> = {
    connected: "bg-emerald-100 text-emerald-800 ring-emerald-300",
    error: "bg-red-100 text-red-800 ring-red-300",
    disconnected: "bg-slate-100 text-slate-700 ring-slate-300",
  };
  const tone = palette[status] ?? palette.disconnected;
  return (
    <span
      className={`inline-flex items-center rounded-full px-2.5 py-0.5 text-xs font-semibold uppercase tracking-wide ring-1 ${tone}`}
    >
      {status}
    </span>
  );
}

export function ConnectorsPanel({
  user,
  connectors,
  loading,
  error,
  onRefresh,
}: {
  user: UserDto;
  connectors: ConnectorDto[];
  loading: boolean;
  error: string | null;
  onRefresh: () => Promise<void>;
}): React.JSX.Element {
  const isAdmin = user.role === "admin";
  const localConnectors = connectors.filter((c) => c.type === "local_file");

  // New database connector form state.
  const [name, setName] = useState("");
  const [connectorType, setConnectorType] = useState<ConnectorType>("postgres");
  const [host, setHost] = useState("");
  const [port, setPort] = useState("5432");
  const [database, setDatabase] = useState("");
  const [schema, setSchema] = useState("public");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [tls, setTls] = useState(false);
  const [createBusy, setCreateBusy] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  // File upload form state.
  const [uploadConnectorId, setUploadConnectorId] = useState("");
  const [uploadName, setUploadName] = useState("");
  const [uploadTableName, setUploadTableName] = useState("");
  const [uploadFile, setUploadFile] = useState<File | null>(null);
  const [uploadBusy, setUploadBusy] = useState(false);
  const [uploadError, setUploadError] = useState<string | null>(null);

  // Per-connector action states.
  const [actionBusyId, setActionBusyId] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<{ tone: "ok" | "err"; text: string } | null>(
    null,
  );

  const fieldClass =
    "rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm text-slate-900 shadow-sm outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200";

  async function onCreateSubmit(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    setCreateError(null);
    setCreateBusy(true);
    try {
      const parsedPort = port.trim().length > 0 ? Number.parseInt(port, 10) : undefined;
      await createConnector({
        name: name.trim(),
        type: connectorType,
        host: host.trim() || undefined,
        port: Number.isFinite(parsedPort) ? parsedPort : undefined,
        database: database.trim() || undefined,
        schema: connectorType === "postgres" && schema.trim() ? schema.trim() : undefined,
        username: username.trim() || undefined,
        password: password.length > 0 ? password : undefined,
        tls,
      });
      setName("");
      setHost("");
      setPassword("");
      setActionNotice({ tone: "ok", text: "Connector created." });
      await onRefresh();
    } catch (cause) {
      setCreateError(errorMessage(cause));
    } finally {
      setCreateBusy(false);
    }
  }

  async function onUploadSubmit(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    if (!uploadFile) {
      setUploadError("Please choose a .csv or .parquet file.");
      return;
    }
    setUploadError(null);
    setUploadBusy(true);
    try {
      const form = new FormData();
      form.append("file", uploadFile);
      form.append("tableName", uploadTableName.trim());
      if (uploadConnectorId) {
        form.append("connectorId", uploadConnectorId);
      } else {
        form.append("name", uploadName.trim());
      }
      const created = await uploadConnectorFile(form);
      setUploadName("");
      setUploadTableName("");
      setUploadFile(null);
      setActionNotice({
        tone: "ok",
        text: `Uploaded table to "${created.name}" (${created.tables.length} table(s) registered).`,
      });
      await onRefresh();
    } catch (cause) {
      setUploadError(errorMessage(cause));
    } finally {
      setUploadBusy(false);
    }
  }

  async function onTest(connector: ConnectorDto): Promise<void> {
    setActionBusyId(connector.id);
    setActionNotice(null);
    try {
      const result = await testConnector(connector.id);
      if (result.success) {
        setActionNotice({
          tone: "ok",
          text: `"${connector.name}" connected — discovered ${result.tables.length} table(s).`,
        });
      } else {
        setActionNotice({
          tone: "err",
          text: `"${connector.name}" test failed: ${result.error ?? "unknown error"}`,
        });
      }
      await onRefresh();
    } catch (cause) {
      setActionNotice({ tone: "err", text: errorMessage(cause) });
    } finally {
      setActionBusyId(null);
    }
  }

  async function onDelete(connector: ConnectorDto): Promise<void> {
    setActionBusyId(connector.id);
    setActionNotice(null);
    try {
      await deleteConnector(connector.id);
      setActionNotice({ tone: "ok", text: `Deleted connector "${connector.name}".` });
      await onRefresh();
    } catch (cause) {
      setActionNotice({ tone: "err", text: errorMessage(cause) });
    } finally {
      setActionBusyId(null);
    }
  }

  async function onToggleQueryable(
    connectorId: string,
    tableId: string,
    nextValue: boolean,
  ): Promise<void> {
    setActionNotice(null);
    try {
      await toggleTableQueryable(connectorId, tableId, nextValue);
      await onRefresh();
    } catch (cause) {
      setActionNotice({ tone: "err", text: errorMessage(cause) });
    }
  }

  return (
    <div className="flex flex-col gap-6">
      {actionNotice !== null && (
        <p
          role="status"
          aria-live="polite"
          className={`rounded-md border px-3 py-2 text-sm ${
            actionNotice.tone === "ok"
              ? "border-emerald-200 bg-emerald-50 text-emerald-800"
              : "border-red-200 bg-red-50 text-red-700"
          }`}
        >
          {actionNotice.text}
        </p>
      )}

      <div className="grid grid-cols-1 gap-6 lg:grid-cols-2">
        {/* Create Database Connector */}
        <section className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
          <h2 className="mb-3 text-base font-semibold text-slate-900">New database connector</h2>
          <form
            className="flex flex-col gap-3"
            onSubmit={(e) => {
              void onCreateSubmit(e);
            }}
          >
            <div className="grid grid-cols-2 gap-3">
              <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                Name
                <input
                  required
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="Production Postgres"
                  className={fieldClass}
                />
              </label>
              <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                Engine
                <select
                  value={connectorType}
                  onChange={(e) => {
                    const next = e.target.value as ConnectorType;
                    setConnectorType(next);
                    setPort(next === "clickhouse" ? "8123" : "5432");
                  }}
                  className={fieldClass}
                >
                  <option value="postgres">PostgreSQL</option>
                  <option value="clickhouse">ClickHouse (HTTP/S)</option>
                </select>
              </label>
            </div>
            <div className="grid grid-cols-3 gap-3">
              <label className="col-span-2 flex flex-col gap-1 text-xs font-medium text-slate-700">
                Host
                <input
                  required
                  value={host}
                  onChange={(e) => setHost(e.target.value)}
                  placeholder="db.internal"
                  className={fieldClass}
                />
              </label>
              <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                Port
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={port}
                  onChange={(e) => setPort(e.target.value)}
                  className={fieldClass}
                />
              </label>
            </div>
            <div className="grid grid-cols-2 gap-3">
              <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                Database
                <input
                  value={database}
                  onChange={(e) => setDatabase(e.target.value)}
                  placeholder={connectorType === "clickhouse" ? "default" : "postgres"}
                  className={fieldClass}
                />
              </label>
              {connectorType === "postgres" && (
                <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                  Schema
                  <input
                    value={schema}
                    onChange={(e) => setSchema(e.target.value)}
                    placeholder="public"
                    className={fieldClass}
                  />
                </label>
              )}
            </div>
            <div className="grid grid-cols-2 gap-3">
              <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                Username
                <input
                  value={username}
                  onChange={(e) => setUsername(e.target.value)}
                  placeholder="calma_ro"
                  className={fieldClass}
                />
              </label>
              <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                Password (encrypted at rest)
                <input
                  type="password"
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  autoComplete="new-password"
                  className={fieldClass}
                />
              </label>
            </div>
            <label className="inline-flex items-center gap-2 text-sm text-slate-700">
              <input
                type="checkbox"
                checked={tls}
                onChange={(e) => setTls(e.target.checked)}
                className="h-4 w-4 rounded border-slate-300 text-indigo-600"
              />
              Require TLS
            </label>
            {createError !== null && (
              <p role="alert" className="rounded-md bg-red-50 px-3 py-2 text-xs text-red-700">
                {createError}
              </p>
            )}
            <div>
              <button
                type="submit"
                disabled={createBusy}
                className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-semibold text-white shadow-sm hover:bg-indigo-700 disabled:opacity-60"
              >
                {createBusy ? "Creating…" : "Create connector"}
              </button>
            </div>
          </form>
        </section>

        {/* Upload CSV / Parquet */}
        <section className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
          <h2 className="mb-3 text-base font-semibold text-slate-900">
            Upload CSV / Parquet dataset
          </h2>
          <form
            className="flex flex-col gap-3"
            onSubmit={(e) => {
              void onUploadSubmit(e);
            }}
          >
            <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
              Attach to existing local_file connector (optional)
              <select
                value={uploadConnectorId}
                onChange={(e) => setUploadConnectorId(e.target.value)}
                className={fieldClass}
              >
                <option value="">Create new local_file connector</option>
                {localConnectors.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.name}
                  </option>
                ))}
              </select>
            </label>
            {!uploadConnectorId && (
              <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
                Connector name
                <input
                  required
                  value={uploadName}
                  onChange={(e) => setUploadName(e.target.value)}
                  placeholder="Quarterly Exports"
                  className={fieldClass}
                />
              </label>
            )}
            <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
              Table name (SQL identifier)
              <input
                required
                value={uploadTableName}
                onChange={(e) => setUploadTableName(e.target.value)}
                placeholder="orders_q4"
                className={fieldClass}
              />
            </label>
            <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
              File (.csv or .parquet)
              <input
                type="file"
                accept=".csv,.parquet"
                required
                onChange={(e) => setUploadFile(e.target.files?.[0] ?? null)}
                className="text-sm text-slate-700 file:mr-3 file:rounded-md file:border file:border-slate-300 file:bg-slate-50 file:px-3 file:py-1 file:text-xs file:font-medium hover:file:bg-slate-100"
              />
            </label>
            {uploadError !== null && (
              <p role="alert" className="rounded-md bg-red-50 px-3 py-2 text-xs text-red-700">
                {uploadError}
              </p>
            )}
            <div>
              <button
                type="submit"
                disabled={uploadBusy}
                className="rounded-md bg-emerald-600 px-4 py-1.5 text-sm font-semibold text-white shadow-sm hover:bg-emerald-700 disabled:opacity-60"
              >
                {uploadBusy ? "Uploading & materializing…" : "Upload file"}
              </button>
            </div>
          </form>
        </section>
      </div>

      {/* Connectors List & Discovered Tables */}
      <section className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
        <div className="mb-4 flex items-center justify-between">
          <h2 className="text-base font-semibold text-slate-900">
            Configured connectors ({connectors.length})
          </h2>
          <button
            type="button"
            disabled={loading}
            onClick={() => {
              void onRefresh();
            }}
            className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-60"
          >
            {loading ? "Refreshing…" : "Refresh"}
          </button>
        </div>

        {error !== null && (
          <p role="alert" className="mb-3 rounded-md bg-red-50 px-3 py-2 text-sm text-red-700">
            {error}
          </p>
        )}

        {connectors.length === 0 ? (
          <p className="text-sm text-slate-600">
            No connectors yet. Add a PostgreSQL or ClickHouse connector, or upload a CSV/Parquet
            file above.
          </p>
        ) : (
          <div className="flex flex-col gap-4">
            {connectors.map((c) => (
              <div key={c.id} className="rounded-md border border-slate-200 p-4">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div className="flex flex-wrap items-center gap-3">
                    <span className="text-sm font-semibold text-slate-900">{c.name}</span>
                    <span className="rounded bg-slate-100 px-2 py-0.5 font-mono text-xs text-slate-700">
                      {c.type}
                    </span>
                    <StatusBadge status={c.status} />
                    {c.host && (
                      <span className="font-mono text-xs text-slate-500">
                        {c.host}
                        {c.port ? `:${c.port}` : ""}
                        {c.database ? `/${c.database}` : ""}
                      </span>
                    )}
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      disabled={actionBusyId === c.id}
                      onClick={() => {
                        void onTest(c);
                      }}
                      className="rounded-md border border-indigo-300 bg-indigo-50 px-3 py-1 text-xs font-semibold text-indigo-700 hover:bg-indigo-100 disabled:opacity-60"
                    >
                      {actionBusyId === c.id ? "Testing…" : "Test & discover"}
                    </button>
                    <button
                      type="button"
                      disabled={actionBusyId === c.id}
                      onClick={() => {
                        void onDelete(c);
                      }}
                      className="rounded-md border border-red-200 bg-white px-3 py-1 text-xs font-medium text-red-700 hover:bg-red-50 disabled:opacity-60"
                    >
                      Delete
                    </button>
                  </div>
                </div>

                {c.lastError && (
                  <p className="mt-2 rounded bg-red-50 px-2.5 py-1.5 font-mono text-xs text-red-700">
                    {c.lastError}
                  </p>
                )}

                {c.tables.length > 0 && (
                  <div className="mt-3 overflow-x-auto">
                    <table className="w-full border-collapse text-left text-xs">
                      <thead>
                        <tr className="border-b border-slate-200 text-slate-500">
                          <th className="py-1.5 pr-3 font-semibold">Schema</th>
                          <th className="py-1.5 pr-3 font-semibold">Table</th>
                          <th className="py-1.5 pr-3 font-semibold">Type</th>
                          <th className="py-1.5 pr-3 font-semibold">Rows</th>
                          <th className="py-1.5 pr-3 font-semibold">Columns</th>
                          <th className="py-1.5 font-semibold">Queryable</th>
                        </tr>
                      </thead>
                      <tbody>
                        {c.tables.map((t) => (
                          <tr key={t.id} className="border-b border-slate-100 last:border-0">
                            <td className="py-1.5 pr-3 font-mono text-slate-600">
                              {t.schemaName}
                            </td>
                            <td className="py-1.5 pr-3 font-mono font-medium text-slate-900">
                              {t.name}
                            </td>
                            <td className="py-1.5 pr-3 text-slate-600">{t.tableType}</td>
                            <td className="py-1.5 pr-3 text-slate-600">
                              {t.rowCount !== null ? t.rowCount.toLocaleString() : "—"}
                            </td>
                            <td className="py-1.5 pr-3 font-mono text-slate-600">
                              {t.columns.map((col) => `${col.name}:${col.dataType}`).join(", ")}
                            </td>
                            <td className="py-1.5">
                              {isAdmin ? (
                                <label className="inline-flex items-center gap-1.5">
                                  <input
                                    type="checkbox"
                                    checked={t.isQueryable}
                                    onChange={(e) => {
                                      void onToggleQueryable(c.id, t.id, e.target.checked);
                                    }}
                                    className="h-3.5 w-3.5 rounded border-slate-300 text-indigo-600"
                                  />
                                  <span>{t.isQueryable ? "Yes" : "Blocked"}</span>
                                </label>
                              ) : (
                                <span>{t.isQueryable ? "Yes" : "Blocked"}</span>
                              )}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
