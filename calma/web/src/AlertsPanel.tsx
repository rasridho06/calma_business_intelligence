import { useCallback, useEffect, useState } from "react";
import type { FormEvent } from "react";

import {
  createAlertDestination,
  deleteAlertDestination,
  listAlertDeliveries,
  listAlertDestinations,
  testAlertDestination,
  updateAlertDestination,
} from "./api";
import type { AlertDeliveryDto, AlertDestinationDto } from "./api";
import { buttonClass, fieldClass, labelClass } from "./SchedulesPanel";
import { ErrorAlert, RunStatusBadge, toStructuredError } from "./SyncPipelinesPanel";
import type { StructuredError } from "./SyncPipelinesPanel";

const TYPE_NAMES = { webhook: "Webhook", slack: "Slack" };
const EVENT_NAMES: Record<AlertDeliveryDto["event"], string> = {
  failed: "Failed",
  still_failing: "Still failing",
  recovered: "Recovered",
  late: "Late",
};
const EMPTY = { name: "", type: "webhook" as "webhook" | "slack", url: "", signingSecret: "" };

/** Alert destinations, their test, and recent deliveries (`Spec 03 FR-20`). */
export function AlertsPanel(): React.JSX.Element {
  const [destinations, setDestinations] = useState<AlertDestinationDto[]>([]);
  const [deliveries, setDeliveries] = useState<AlertDeliveryDto[]>([]);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<StructuredError | null>(null);

  const [editing, setEditing] = useState<AlertDestinationDto | null>(null);
  const [draft, setDraft] = useState(EMPTY);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<StructuredError | null>(null);

  const [busyId, setBusyId] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [actionError, setActionError] = useState<StructuredError | null>(null);

  const refresh = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const [nextDestinations, nextDeliveries] = await Promise.all([
        listAlertDestinations(),
        listAlertDeliveries(),
      ]);
      setDestinations(nextDestinations);
      setDeliveries(nextDeliveries);
    } catch (cause) {
      setLoadError(toStructuredError(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  function closeForm(): void {
    setEditing(null);
    setDraft(EMPTY);
    setSaveError(null);
  }

  async function onSubmit(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    setSaving(true);
    setSaveError(null);
    setActionError(null);
    setNotice(null);
    // An empty field keeps the stored value, which the server never returns.
    const input = {
      name: draft.name,
      type: draft.type,
      url: draft.url.trim() || undefined,
      signingSecret:
        draft.type === "webhook" ? draft.signingSecret.trim() || undefined : undefined,
    };
    try {
      const saved =
        editing === null
          ? await createAlertDestination(input)
          : await updateAlertDestination(editing.id, input);
      closeForm();
      setNotice(`${editing === null ? "Added" : "Saved"} destination "${saved.name}".`);
      await refresh();
    } catch (cause) {
      setSaveError(toStructuredError(cause));
    } finally {
      setSaving(false);
    }
  }

  async function act(
    destination: AlertDestinationDto,
    action: () => Promise<string>,
  ): Promise<void> {
    setBusyId(destination.id);
    setActionError(null);
    setNotice(null);
    try {
      setNotice(await action());
      await refresh();
    } catch (cause) {
      setActionError(toStructuredError(cause));
    } finally {
      setBusyId(null);
    }
  }

  async function sendTest(destination: AlertDestinationDto): Promise<string> {
    const result = await testAlertDestination(destination.id);
    if (!result.delivered) {
      throw new Error(`The test message to "${destination.name}" failed: ${result.error}.`);
    }
    return `Sent a test message to "${destination.name}".`;
  }

  const destinationName = (id: string) => destinations.find((d) => d.id === id)?.name ?? id;

  return (
    <div className="flex flex-col gap-6">
      {notice !== null && (
        <p
          role="status"
          aria-live="polite"
          className="rounded-md border border-emerald-200 bg-emerald-50 px-3 py-2 text-sm text-emerald-800"
        >
          {notice}
        </p>
      )}
      {actionError !== null && <ErrorAlert error={actionError} />}

      <section
        aria-labelledby="alert-form-heading"
        className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
      >
        <h2 id="alert-form-heading" className="text-base font-semibold text-slate-900">
          {editing === null ? "Add alert destination" : `Edit destination ${editing.name}`}
        </h2>
        <p className="mb-4 mt-0.5 text-xs text-slate-500">
          Every destination gets a message when a schedule starts to fail, keeps failing for a
          day, works again, or is late.
        </p>
        <form
          noValidate
          autoComplete="off"
          className="flex flex-col gap-4"
          onSubmit={(event) => {
            void onSubmit(event);
          }}
        >
          <div className="grid grid-cols-1 gap-3 md:grid-cols-4">
            <div className="flex flex-col gap-1">
              <label htmlFor="alert-name" className={labelClass}>Destination name</label>
              <input
                id="alert-name"
                value={draft.name}
                onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                placeholder="Data team"
                className={fieldClass}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="alert-type" className={labelClass}>Type</label>
              <select
                id="alert-type"
                value={draft.type}
                disabled={editing !== null}
                onChange={(e) =>
                  setDraft({ ...draft, type: e.target.value as typeof draft.type })
                }
                className={fieldClass}
              >
                <option value="webhook">Webhook</option>
                <option value="slack">Slack</option>
              </select>
            </div>
            <div className="flex flex-col gap-1 md:col-span-2">
              <label htmlFor="alert-url" className={labelClass}>URL</label>
              <input
                id="alert-url"
                type="url"
                aria-describedby="alert-url-hint"
                value={draft.url}
                onChange={(e) => setDraft({ ...draft, url: e.target.value })}
                placeholder={
                  draft.type === "slack"
                    ? "https://hooks.slack.com/services/…"
                    : "https://example.com/hooks/calma"
                }
                className={fieldClass}
              />
              <p id="alert-url-hint" className="text-xs text-slate-500">
                {editing === null
                  ? "Stored encrypted and not shown again."
                  : "Leave empty to keep the stored URL."}
              </p>
            </div>
          </div>
          {draft.type === "webhook" && (
            <div className="flex flex-col gap-1">
              <label htmlFor="alert-secret" className={labelClass}>Signing secret</label>
              <input
                id="alert-secret"
                type="password"
                autoComplete="new-password"
                aria-describedby="alert-secret-hint"
                value={draft.signingSecret}
                onChange={(e) => setDraft({ ...draft, signingSecret: e.target.value })}
                className={fieldClass}
              />
              <p id="alert-secret-hint" className="text-xs text-slate-500">
                {editing === null ? (
                  <>
                    Create one with <code>openssl rand -base64 32</code> and give it to the
                    receiver, which uses it to check that a message is from Calma.
                  </>
                ) : (
                  "Leave empty to keep the stored secret."
                )}
              </p>
            </div>
          )}
          {saveError !== null && <ErrorAlert error={saveError} />}
          <div className="flex gap-2">
            <button
              type="submit"
              disabled={saving}
              className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-semibold text-white shadow-sm hover:bg-indigo-700 disabled:opacity-60"
            >
              {saving ? "Saving…" : editing === null ? "Add destination" : "Save changes"}
            </button>
            {editing !== null && (
              <button type="button" onClick={closeForm} className={buttonClass}>
                Cancel editing
              </button>
            )}
          </div>
        </form>
      </section>

      <section
        aria-labelledby="alert-list-heading"
        className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
      >
        <div className="mb-4 flex items-center justify-between gap-3">
          <h2 id="alert-list-heading" className="text-base font-semibold text-slate-900">
            Destinations ({destinations.length} of 10)
          </h2>
          <button
            type="button"
            disabled={loading}
            onClick={() => {
              void refresh();
            }}
            className={buttonClass}
          >
            {loading ? "Refreshing…" : "Refresh"}
          </button>
        </div>
        {loadError !== null && <ErrorAlert error={loadError} />}
        {destinations.length === 0 && loadError === null && !loading && (
          <p className="text-sm text-slate-600">
            No destinations yet. Nobody is told when a schedule fails.
          </p>
        )}
        <ul className="flex flex-col gap-3">
          {destinations.map((d) => {
            const busy = busyId === d.id;
            return (
              <li
                key={d.id}
                aria-label={d.name}
                className="flex flex-wrap items-center justify-between gap-3 rounded-md border border-slate-200 p-4"
              >
                <div className="min-w-0 text-xs text-slate-500">
                  <p className="flex flex-wrap items-center gap-2">
                    <span className="break-all text-sm font-semibold text-slate-900">
                      {d.name}
                    </span>
                    {!d.enabled && (
                      <span className="rounded-full bg-amber-50 px-2 py-0.5 font-semibold text-amber-800 ring-1 ring-amber-200">
                        Off
                      </span>
                    )}
                  </p>
                  <p className="break-all">
                    {TYPE_NAMES[d.type]} at {d.urlHost}
                  </p>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      void act(d, () => sendTest(d));
                    }}
                    className={buttonClass}
                  >
                    {busy ? "Working…" : "Send test"}
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      void act(d, async () => {
                        await updateAlertDestination(d.id, { enabled: !d.enabled });
                        return `Turned ${d.enabled ? "off" : "on"} destination "${d.name}".`;
                      });
                    }}
                    className={buttonClass}
                  >
                    {d.enabled ? "Turn off" : "Turn on"}
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      setEditing(d);
                      setDraft({ ...EMPTY, name: d.name, type: d.type });
                      setSaveError(null);
                      document.getElementById("alert-name")?.focus();
                    }}
                    className={buttonClass}
                  >
                    Edit
                  </button>
                  {confirmDeleteId === d.id ? (
                    <>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => {
                          setConfirmDeleteId(null);
                          if (editing?.id === d.id) closeForm();
                          void act(d, async () => {
                            await deleteAlertDestination(d.id);
                            return `Deleted destination "${d.name}".`;
                          });
                        }}
                        className="rounded-md bg-red-600 px-3 py-1 text-xs font-semibold text-white hover:bg-red-700 disabled:opacity-60"
                      >
                        Confirm delete
                      </button>
                      <button
                        type="button"
                        onClick={() => setConfirmDeleteId(null)}
                        className={buttonClass}
                      >
                        Keep
                      </button>
                    </>
                  ) : (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirmDeleteId(d.id)}
                      className={buttonClass}
                    >
                      Delete
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      </section>

      <section
        aria-labelledby="alert-deliveries-heading"
        className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
      >
        <h2 id="alert-deliveries-heading" className="mb-3 text-base font-semibold text-slate-900">
          Recent deliveries
        </h2>
        {deliveries.length === 0 ? (
          <p className="text-sm text-slate-600">No alerts yet. Test messages are not listed.</p>
        ) : (
          <div className="overflow-x-auto">
            <table
              aria-labelledby="alert-deliveries-heading"
              className="w-full border-collapse text-left text-xs"
            >
              <thead>
                <tr className="border-b border-slate-200 text-slate-500">
                  {["Created", "Schedule", "Event", "Destination", "Status", "Attempts", "Last error"].map(
                    (title) => (
                      <th key={title} scope="col" className="py-1.5 pr-4 font-semibold">
                        {title}
                      </th>
                    ),
                  )}
                </tr>
              </thead>
              <tbody>
                {deliveries.map((d) => (
                  <tr key={d.id} className="border-b border-slate-100 text-slate-800">
                    <td className="whitespace-nowrap py-1.5 pr-4">
                      {new Date(d.createdAt).toLocaleString()}
                    </td>
                    <td className="break-all py-1.5 pr-4">{d.scheduleName}</td>
                    <td className="py-1.5 pr-4">{EVENT_NAMES[d.event]}</td>
                    <td className="break-all py-1.5 pr-4">{destinationName(d.destinationId)}</td>
                    <td className="py-1.5 pr-4">
                      <RunStatusBadge status={d.status} />
                    </td>
                    <td className="py-1.5 pr-4">{d.attempts}</td>
                    <td className="py-1.5">{d.lastError}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
