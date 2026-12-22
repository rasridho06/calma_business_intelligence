import { useCallback, useEffect, useState } from "react";
import type { FormEvent } from "react";

import {
  ApiError,
  blameAsset,
  diffCommits,
  rollbackCommit,
} from "./api";
import type {
  AssetKind,
  AssetMutation,
  AssetTarget,
  BlameResponse,
  CommitDto,
  StructuralDiffResponse,
} from "./api";

function toErrorInfo(cause: unknown): { code: string; message: string; details?: unknown } {
  if (cause instanceof ApiError) {
    return { code: cause.code, message: cause.message, details: cause.details };
  }
  if (cause instanceof Error) {
    return { code: "ERROR", message: cause.message };
  }
  return { code: "ERROR", message: "unexpected error" };
}

function formatJsonValue(value: unknown): string {
  if (value === undefined) {
    return "—";
  }
  if (typeof value === "string") {
    return value;
  }
  return JSON.stringify(value);
}

export interface CommitModalProps {
  open: boolean;
  mutations: AssetMutation[];
  headCommitId: string | null;
  busy: boolean;
  error: { code: string; message: string; details?: unknown } | null;
  onClose: () => void;
  onConfirm: (message: string) => Promise<void>;
}

export function CommitModal({
  open,
  mutations,
  headCommitId,
  busy,
  error,
  onClose,
  onConfirm,
}: CommitModalProps): React.JSX.Element | null {
  const [message, setMessage] = useState("");

  useEffect(() => {
    if (open) {
      setMessage("");
    }
  }, [open]);

  if (!open) {
    return null;
  }

  function onSubmit(event: FormEvent<HTMLFormElement>): void {
    event.preventDefault();
    const trimmed = message.trim();
    if (!trimmed) {
      return;
    }
    void onConfirm(trimmed);
  }

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="commit-modal-title"
      className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/40 p-4"
    >
      <div className="w-full max-w-lg rounded-lg border border-slate-200 bg-white p-5 shadow-xl">
        <div className="flex items-start justify-between gap-2">
          <div>
            <h3 id="commit-modal-title" className="text-base font-semibold text-slate-900">
              Commit workspace changes
            </h3>
            <p className="mt-0.5 text-xs text-slate-500">
              Base HEAD:{" "}
              <span className="font-mono">
                {headCommitId ? headCommitId.slice(0, 8) : "(initial commit)"}
              </span>
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="rounded px-2 py-1 text-sm text-slate-500 hover:bg-slate-100 hover:text-slate-700"
          >
            Close
          </button>
        </div>

        <form className="mt-4 flex flex-col gap-3" onSubmit={onSubmit}>
          <div className="max-h-44 overflow-auto rounded-md border border-slate-200 bg-slate-50 p-2.5 text-xs">
            <p className="mb-1.5 font-semibold text-slate-700">
              Staged mutations ({mutations.length})
            </p>
            {mutations.length === 0 ? (
              <p className="text-slate-500">No uncommitted changes.</p>
            ) : (
              <ul className="flex flex-col gap-1">
                {mutations.map((m) => (
                  <li
                    key={`${m.assetType}:${m.assetId}`}
                    className="flex items-center gap-2 font-mono text-slate-700"
                  >
                    <span
                      className={`rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase ${
                        m.action === "create"
                          ? "bg-emerald-100 text-emerald-800"
                          : m.action === "delete"
                            ? "bg-red-100 text-red-800"
                            : "bg-amber-100 text-amber-800"
                      }`}
                    >
                      {m.action}
                    </span>
                    <span>
                      {m.assetType}:{m.assetId}
                    </span>
                  </li>
                ))}
              </ul>
            )}
          </div>

          <label className="flex flex-col gap-1 text-xs font-medium text-slate-700">
            Commit message
            <textarea
              required
              rows={3}
              value={message}
              onChange={(e) => setMessage(e.target.value)}
              placeholder="Describe the BI asset changes…"
              className="rounded-md border border-slate-300 bg-white px-3 py-2 text-sm text-slate-900 outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200"
            />
          </label>

          {error && (
            <div
              role="alert"
              className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-800"
            >
              <span className="mr-1.5 rounded bg-red-100 px-1 py-0.5 font-mono font-semibold text-red-900">
                {error.code}
              </span>
              <span>{error.message}</span>
              {error.details !== undefined && (
                <pre className="mt-1 overflow-auto font-mono text-[10px] text-red-900">
                  {JSON.stringify(error.details, null, 2)}
                </pre>
              )}
            </div>
          )}

          <div className="flex items-center justify-end gap-2 pt-1">
            <button
              type="button"
              onClick={onClose}
              className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 hover:bg-slate-50"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={busy || mutations.length === 0 || message.trim().length === 0}
              className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-semibold text-white hover:bg-indigo-700 disabled:opacity-60"
            >
              {busy ? "Committing…" : "Commit changes"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}

export interface VcsDrawerProps {
  commits: CommitDto[];
  availableAssets: AssetTarget[];
  onRefreshAll: () => Promise<void>;
  onNotify: (message: string) => void;
  /** Rollback reloads the workspace from HEAD, which would drop uncommitted drafts. */
  hasDrafts?: boolean;
}

export function VcsDrawer({
  commits,
  availableAssets,
  onRefreshAll,
  onNotify,
  hasDrafts = false,
}: VcsDrawerProps): React.JSX.Element {
  const [fromCommitId, setFromCommitId] = useState<string>("");
  const [toCommitId, setToCommitId] = useState<string>("");
  const [diffResult, setDiffResult] = useState<StructuralDiffResponse | null>(null);
  const [diffBusy, setDiffBusy] = useState(false);

  const [blameTarget, setBlameTarget] = useState<string>("");
  const [blameResult, setBlameResult] = useState<BlameResponse | null>(null);
  const [blameBusy, setBlameBusy] = useState(false);

  const [rollbackCommitId, setRollbackCommitId] = useState<string>("");
  const [rollbackMessage, setRollbackMessage] = useState<string>("");
  const [selectedRollbackTargets, setSelectedRollbackTargets] = useState<Set<string>>(
    () => new Set(),
  );
  const [rollbackBusy, setRollbackBusy] = useState(false);

  const [error, setError] = useState<{ code: string; message: string; details?: unknown } | null>(
    null,
  );

  // Default diff selectors to previous -> HEAD when commits arrive.
  useEffect(() => {
    if (commits.length === 0) {
      return;
    }
    const newest = commits[0]?.id ?? "";
    const previous = commits[1]?.id ?? newest;
    setToCommitId((cur) => (cur && commits.some((c) => c.id === cur) ? cur : newest));
    setFromCommitId((cur) => (cur && commits.some((c) => c.id === cur) ? cur : previous));
    setRollbackCommitId((cur) =>
      cur && commits.some((c) => c.id === cur) ? cur : previous,
    );
  }, [commits]);

  useEffect(() => {
    if (availableAssets.length === 0) {
      return;
    }
    setBlameTarget((cur) => {
      if (
        cur &&
        availableAssets.some((a) => `${a.assetType}:${a.assetId}` === cur)
      ) {
        return cur;
      }
      const first = availableAssets[0];
      return first ? `${first.assetType}:${first.assetId}` : "";
    });
  }, [availableAssets]);

  const runDiff = useCallback(async () => {
    if (!fromCommitId || !toCommitId) {
      return;
    }
    setDiffBusy(true);
    setError(null);
    try {
      const res = await diffCommits(fromCommitId, toCommitId);
      setDiffResult(res);
    } catch (cause) {
      setDiffResult(null);
      setError(toErrorInfo(cause));
    } finally {
      setDiffBusy(false);
    }
  }, [fromCommitId, toCommitId]);

  const runBlame = useCallback(async () => {
    if (!blameTarget) {
      return;
    }
    const sep = blameTarget.indexOf(":");
    if (sep <= 0) {
      return;
    }
    const assetType = blameTarget.slice(0, sep) as AssetKind;
    const assetId = blameTarget.slice(sep + 1);
    setBlameBusy(true);
    setError(null);
    try {
      const res = await blameAsset(assetType, assetId);
      setBlameResult(res);
    } catch (cause) {
      setBlameResult(null);
      setError(toErrorInfo(cause));
    } finally {
      setBlameBusy(false);
    }
  }, [blameTarget]);

  function toggleRollbackTarget(key: string): void {
    setSelectedRollbackTargets((prev) => {
      const next = new Set(prev);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      return next;
    });
  }

  async function runRollback(partial: boolean): Promise<void> {
    if (!rollbackCommitId) {
      return;
    }
    const targets: AssetTarget[] | undefined = partial
      ? Array.from(selectedRollbackTargets).map((key) => {
          const sep = key.indexOf(":");
          return {
            assetType: key.slice(0, sep) as AssetKind,
            assetId: key.slice(sep + 1),
          };
        })
      : undefined;

    if (partial && (!targets || targets.length === 0)) {
      setError({
        code: "VALIDATION_ERROR",
        message: "Select at least one asset for partial rollback.",
      });
      return;
    }

    setRollbackBusy(true);
    setError(null);
    try {
      const commit = await rollbackCommit(rollbackCommitId, {
        message: rollbackMessage.trim() || undefined,
        assetTargets: targets,
      });
      setRollbackMessage("");
      setSelectedRollbackTargets(new Set());
      onNotify(
        `Created rollback commit ${commit.id.slice(0, 8)} ("${commit.message}").`,
      );
      await onRefreshAll();
    } catch (cause) {
      setError(toErrorInfo(cause));
    } finally {
      setRollbackBusy(false);
    }
  }

  return (
    <div className="flex flex-col gap-5">
      {error && (
        <div
          role="alert"
          className="rounded-md border border-red-200 bg-red-50 px-3.5 py-2.5 text-sm text-red-800"
        >
          <span className="mr-2 rounded bg-red-100 px-1.5 py-0.5 font-mono text-xs font-semibold text-red-900">
            {error.code}
          </span>
          <span>{error.message}</span>
          {error.details !== undefined && (
            <pre className="mt-1 overflow-auto font-mono text-[11px] text-red-900">
              {JSON.stringify(error.details, null, 2)}
            </pre>
          )}
        </div>
      )}

      {/* Commit History Timeline */}
      <section className="rounded-lg border border-slate-200 bg-white p-4">
        <div className="mb-3 flex items-center justify-between gap-2">
          <h3 className="text-sm font-semibold text-slate-900">
            Commit history ({commits.length})
          </h3>
          <button
            type="button"
            disabled={hasDrafts}
            onClick={() => {
              void onRefreshAll();
            }}
            className="rounded-md border border-slate-300 bg-white px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50"
          >
            Refresh
          </button>
        </div>
        {hasDrafts && (
          <p className="mb-3 rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-900">
            Commit or discard your uncommitted drafts before refreshing: a refresh
            reloads the workspace from HEAD.
          </p>
        )}

        {commits.length === 0 ? (
          <p className="text-xs text-slate-500">
            No commits yet. Author an asset and click Commit changes… to create the first
            immutable commit on branch main.
          </p>
        ) : (
          <div className="max-h-64 overflow-auto">
            <table className="w-full border-collapse text-left text-xs">
              <thead className="sticky top-0 bg-slate-50">
                <tr className="border-b border-slate-200 text-slate-500">
                  <th className="py-2 pr-3 font-semibold">Commit</th>
                  <th className="py-2 pr-3 font-semibold">Message</th>
                  <th className="py-2 pr-3 font-semibold">Author</th>
                  <th className="py-2 pr-3 font-semibold">Changes</th>
                  <th className="py-2 font-semibold">Created</th>
                </tr>
              </thead>
              <tbody>
                {commits.map((commit, idx) => (
                  <tr
                    key={commit.id}
                    data-testid={`commit-row-${commit.id}`}
                    className="border-b border-slate-100 last:border-0"
                  >
                    <td className="whitespace-nowrap py-2 pr-3 font-mono text-slate-800">
                      {commit.id.slice(0, 8)}
                      {idx === 0 && (
                        <span className="ml-1.5 rounded bg-indigo-100 px-1.5 py-0.5 text-[10px] font-semibold text-indigo-800">
                          HEAD
                        </span>
                      )}
                    </td>
                    <td className="py-2 pr-3 font-medium text-slate-900">{commit.message}</td>
                    <td className="whitespace-nowrap py-2 pr-3 text-slate-600">
                      {commit.authorEmail}
                    </td>
                    <td className="py-2 pr-3">
                      <div className="flex flex-wrap gap-1">
                        {commit.changedAssets.map((ca) => (
                          <span
                            key={`${commit.id}-${ca.assetType}:${ca.assetId}`}
                            className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] text-slate-700"
                          >
                            {ca.action} {ca.assetType}:{ca.assetId}
                          </span>
                        ))}
                      </div>
                    </td>
                    <td className="whitespace-nowrap py-2 text-slate-500">
                      {commit.createdAt}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* Structural Diff */}
      <section className="rounded-lg border border-slate-200 bg-white p-4">
        <h3 className="mb-3 text-sm font-semibold text-slate-900">Structural diff</h3>
        <div className="flex flex-wrap items-end gap-3">
          <label className="flex min-w-52 flex-1 flex-col gap-1 text-xs font-medium text-slate-700">
            From commit
            <select
              aria-label="Diff from commit"
              value={fromCommitId}
              onChange={(e) => setFromCommitId(e.target.value)}
              className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs text-slate-900"
            >
              {commits.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.id.slice(0, 8)} — {c.message}
                </option>
              ))}
            </select>
          </label>
          <label className="flex min-w-52 flex-1 flex-col gap-1 text-xs font-medium text-slate-700">
            To commit
            <select
              aria-label="Diff to commit"
              value={toCommitId}
              onChange={(e) => setToCommitId(e.target.value)}
              className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs text-slate-900"
            >
              {commits.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.id.slice(0, 8)} — {c.message}
                </option>
              ))}
            </select>
          </label>
          <button
            type="button"
            disabled={diffBusy || !fromCommitId || !toCommitId}
            onClick={() => {
              void runDiff();
            }}
            className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-60"
          >
            {diffBusy ? "Comparing…" : "Compare commits"}
          </button>
        </div>

        {diffResult && (
          <div className="mt-3 overflow-auto rounded-md border border-slate-200">
            {diffResult.entries.length === 0 ? (
              <p className="p-3 text-xs text-slate-500">
                No structural differences between these two commits.
              </p>
            ) : (
              <table className="w-full border-collapse text-left text-xs">
                <thead className="bg-slate-50 text-slate-500">
                  <tr className="border-b border-slate-200">
                    <th className="px-3 py-2 font-semibold">Asset</th>
                    <th className="px-3 py-2 font-semibold">Kind</th>
                    <th className="px-3 py-2 font-semibold">Field path</th>
                    <th className="px-3 py-2 font-semibold">Before</th>
                    <th className="px-3 py-2 font-semibold">After</th>
                  </tr>
                </thead>
                <tbody>
                  {diffResult.entries.flatMap((entry) =>
                    entry.fieldDiffs.length === 0
                      ? [
                          <tr
                            key={`${entry.assetType}:${entry.assetId}`}
                            className="border-b border-slate-100 last:border-0"
                          >
                            <td className="px-3 py-1.5 font-mono text-slate-800">
                              {entry.assetType}:{entry.assetId}
                            </td>
                            <td className="px-3 py-1.5 uppercase text-slate-700">
                              {entry.changeKind}
                            </td>
                            <td className="px-3 py-1.5 font-mono text-slate-500">(asset)</td>
                            <td className="px-3 py-1.5 font-mono text-slate-500">—</td>
                            <td className="px-3 py-1.5 font-mono text-slate-500">—</td>
                          </tr>,
                        ]
                      : entry.fieldDiffs.map((fd) => (
                          <tr
                            key={`${entry.assetType}:${entry.assetId}:${fd.path}`}
                            className="border-b border-slate-100 last:border-0"
                          >
                            <td className="whitespace-nowrap px-3 py-1.5 font-mono text-slate-800">
                              {entry.assetType}:{entry.assetId}
                            </td>
                            <td className="whitespace-nowrap px-3 py-1.5">
                              <span
                                className={`rounded px-1.5 py-0.5 text-[10px] font-semibold uppercase ${
                                  entry.changeKind === "added"
                                    ? "bg-emerald-100 text-emerald-800"
                                    : entry.changeKind === "removed"
                                      ? "bg-red-100 text-red-800"
                                      : "bg-amber-100 text-amber-800"
                                }`}
                              >
                                {entry.changeKind}
                              </span>
                            </td>
                            <td className="whitespace-nowrap px-3 py-1.5 font-mono text-indigo-700">
                              {fd.path}
                            </td>
                            <td className="max-w-xs truncate px-3 py-1.5 font-mono text-red-700">
                              {formatJsonValue(fd.before)}
                            </td>
                            <td className="max-w-xs truncate px-3 py-1.5 font-mono text-emerald-700">
                              {formatJsonValue(fd.after)}
                            </td>
                          </tr>
                        )),
                  )}
                </tbody>
              </table>
            )}
          </div>
        )}
      </section>

      {/* Field Blame */}
      <section className="rounded-lg border border-slate-200 bg-white p-4">
        <h3 className="mb-3 text-sm font-semibold text-slate-900">Field blame</h3>
        <div className="flex flex-wrap items-end gap-3">
          <label className="flex min-w-60 flex-1 flex-col gap-1 text-xs font-medium text-slate-700">
            Asset
            <select
              aria-label="Blame asset"
              value={blameTarget}
              onChange={(e) => setBlameTarget(e.target.value)}
              className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs text-slate-900"
            >
              {availableAssets.map((a) => {
                const key = `${a.assetType}:${a.assetId}`;
                return (
                  <option key={key} value={key}>
                    {key}
                  </option>
                );
              })}
            </select>
          </label>
          <button
            type="button"
            disabled={blameBusy || !blameTarget}
            onClick={() => {
              void runBlame();
            }}
            className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-60"
          >
            {blameBusy ? "Loading…" : "Inspect blame"}
          </button>
        </div>

        {blameResult && (
          <div className="mt-3 overflow-auto rounded-md border border-slate-200">
            <table className="w-full border-collapse text-left text-xs">
              <thead className="bg-slate-50 text-slate-500">
                <tr className="border-b border-slate-200">
                  <th className="px-3 py-2 font-semibold">Field path</th>
                  <th className="px-3 py-2 font-semibold">Commit</th>
                  <th className="px-3 py-2 font-semibold">Author</th>
                  <th className="px-3 py-2 font-semibold">Message</th>
                  <th className="px-3 py-2 font-semibold">Updated</th>
                </tr>
              </thead>
              <tbody>
                {blameResult.fields.map((field) => (
                  <tr
                    key={field.path}
                    className="border-b border-slate-100 last:border-0"
                  >
                    <td className="whitespace-nowrap px-3 py-1.5 font-mono text-indigo-700">
                      {field.path}
                    </td>
                    <td className="whitespace-nowrap px-3 py-1.5 font-mono text-slate-700">
                      {field.commitId.slice(0, 8)}
                    </td>
                    <td className="whitespace-nowrap px-3 py-1.5 text-slate-600">
                      {field.authorEmail}
                    </td>
                    <td className="px-3 py-1.5 text-slate-900">{field.message}</td>
                    <td className="whitespace-nowrap px-3 py-1.5 text-slate-500">
                      {field.updatedAt}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* Full / Partial Rollback */}
      <section className="rounded-lg border border-slate-200 bg-white p-4">
        <h3 className="mb-1 text-sm font-semibold text-slate-900">
          Rollback (creates a new immutable commit)
        </h3>
        <p className="mb-3 text-xs text-slate-500">
          Previous commits remain intact in history. Select specific assets for a partial
          rollback or roll back the entire workspace tree.
        </p>

        <div className="flex flex-col gap-3">
          <div className="flex flex-wrap items-end gap-3">
            <label className="flex min-w-60 flex-1 flex-col gap-1 text-xs font-medium text-slate-700">
              Target commit
              <select
                aria-label="Rollback target commit"
                value={rollbackCommitId}
                onChange={(e) => setRollbackCommitId(e.target.value)}
                className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs text-slate-900"
              >
                {commits.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.id.slice(0, 8)} — {c.message}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex min-w-52 flex-1 flex-col gap-1 text-xs font-medium text-slate-700">
              Optional message
              <input
                type="text"
                value={rollbackMessage}
                onChange={(e) => setRollbackMessage(e.target.value)}
                placeholder="Restore previous version…"
                className="rounded-md border border-slate-300 bg-white px-2.5 py-1.5 text-xs text-slate-900"
              />
            </label>
          </div>

          {availableAssets.length > 0 && (
            <div className="flex flex-wrap gap-2">
              {availableAssets.map((a) => {
                const key = `${a.assetType}:${a.assetId}`;
                const checked = selectedRollbackTargets.has(key);
                return (
                  <label
                    key={key}
                    className={`inline-flex cursor-pointer items-center gap-1.5 rounded border px-2 py-1 font-mono text-[11px] ${
                      checked
                        ? "border-indigo-400 bg-indigo-50 text-indigo-800"
                        : "border-slate-200 bg-slate-50 text-slate-700"
                    }`}
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={() => toggleRollbackTarget(key)}
                    />
                    <span>{key}</span>
                  </label>
                );
              })}
            </div>
          )}

          {hasDrafts && (
            <p className="rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-900">
              Commit or discard your uncommitted drafts before rolling back: a rollback
              reloads the workspace from HEAD.
            </p>
          )}
          <div className="flex flex-wrap items-center gap-2">
            <button
              type="button"
              disabled={
                hasDrafts ||
                rollbackBusy ||
                !rollbackCommitId ||
                selectedRollbackTargets.size === 0
              }
              onClick={() => {
                void runRollback(true);
              }}
              className="rounded-md border border-indigo-300 bg-indigo-50 px-3 py-1.5 text-xs font-semibold text-indigo-800 hover:bg-indigo-100 disabled:opacity-50"
            >
              Partial rollback (selected assets)
            </button>
            <button
              type="button"
              disabled={hasDrafts || rollbackBusy || !rollbackCommitId}
              onClick={() => {
                void runRollback(false);
              }}
              className="rounded-md border border-amber-300 bg-amber-50 px-3 py-1.5 text-xs font-semibold text-amber-900 hover:bg-amber-100 disabled:opacity-50"
            >
              Full workspace rollback
            </button>
          </div>
        </div>
      </section>
    </div>
  );
}
