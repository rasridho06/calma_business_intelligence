import { useCallback, useEffect, useState } from "react";
import type { FormEvent } from "react";

import {
  createSchedule,
  deleteSchedule,
  listDbtProjects,
  listOwners,
  listSchedules,
  listSyncPipelines,
  previewSchedule,
  runSchedule,
  updateSchedule,
} from "./api";
import type {
  ActivityTarget,
  DbtProjectRefDto,
  ScheduleDto,
  ScheduleInput,
  SyncPipelineDto,
  UserDto,
  UserRefDto,
} from "./api";
import { formatInZone } from "./scheduleTime";
import { ErrorAlert, RunStatusBadge, toStructuredError } from "./SyncPipelinesPanel";
import type { StructuredError } from "./SyncPipelinesPanel";

const TIME_ZONES = [...new Set(["UTC", ...Intl.supportedValuesOf("timeZone")])];

export const fieldClass =
  "w-full min-w-0 rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm text-slate-900 shadow-sm outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200";
export const labelClass = "text-xs font-medium text-slate-700";
export const buttonClass =
  "rounded-md border border-slate-300 bg-white px-3 py-1 text-xs font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-60";

interface Draft {
  name: string;
  description: string;
  ownerId: string;
  cron: string;
  timezone: string;
  syncPipelineIds: string[];
  dbtProjectId: string;
  dbtCommand: "run" | "test" | "build";
  dbtSelect: string;
  dbtExclude: string;
  alertsEnabled: boolean;
  /** Empty means no limit. */
  lateAfterMinutes: string;
}

function emptyDraft(user: UserDto): Draft {
  return {
    name: "",
    description: "",
    ownerId: user.id,
    cron: "0 6 * * *",
    timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
    syncPipelineIds: [],
    dbtProjectId: "",
    dbtCommand: "build",
    dbtSelect: "",
    dbtExclude: "",
    alertsEnabled: true,
    lateAfterMinutes: "",
  };
}

function toDraft(schedule: ScheduleDto): Draft {
  return {
    name: schedule.name,
    description: schedule.description,
    ownerId: schedule.owner.id,
    cron: schedule.cron,
    timezone: schedule.timezone,
    syncPipelineIds: schedule.syncPipelineIds,
    dbtProjectId: schedule.dbt?.projectId ?? "",
    dbtCommand: schedule.dbt?.command ?? "build",
    dbtSelect: schedule.dbt?.select ?? "",
    dbtExclude: schedule.dbt?.exclude ?? "",
    alertsEnabled: schedule.alertsEnabled,
    lateAfterMinutes: String(schedule.lateAfterMinutes ?? ""),
  };
}

function toInput(draft: Draft): ScheduleInput {
  return {
    name: draft.name.trim(),
    description: draft.description,
    ownerId: draft.ownerId,
    cron: draft.cron,
    timezone: draft.timezone,
    syncPipelineIds: draft.syncPipelineIds,
    dbt:
      draft.dbtProjectId === ""
        ? null
        : {
            projectId: draft.dbtProjectId,
            command: draft.dbtCommand,
            select: draft.dbtSelect.trim() || null,
            exclude: draft.dbtExclude.trim() || null,
          },
    alertsEnabled: draft.alertsEnabled,
    lateAfterMinutes: draft.lateAfterMinutes === "" ? null : Number(draft.lateAfterMinutes),
  };
}

/** The next five times, as the server calculates them. */
function Upcoming({ cron, timezone }: { cron: string; timezone: string }): React.JSX.Element {
  const [times, setTimes] = useState<string[]>([]);
  const [error, setError] = useState<StructuredError | null>(null);

  useEffect(() => {
    let current = true;
    const timer = setTimeout(() => {
      previewSchedule(cron, timezone).then(
        (preview) => {
          if (!current) return;
          setTimes(preview.occurrences);
          setError(null);
        },
        (cause: unknown) => {
          if (!current) return;
          setTimes([]);
          setError(toStructuredError(cause));
        },
      );
    }, 300);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [cron, timezone]);

  if (error !== null) {
    return <ErrorAlert error={error} />;
  }
  return (
    <div className="overflow-x-auto">
      <table aria-label="Next five times" className="border-collapse text-left text-xs">
        <thead>
          <tr className="border-b border-slate-200 text-slate-500">
            <th scope="col" className="py-1 pr-6 font-semibold">Next times in {timezone}</th>
            <th scope="col" className="py-1 font-semibold">In UTC</th>
          </tr>
        </thead>
        <tbody>
          {times.map((time) => (
            <tr key={time}>
              <td className="py-0.5 pr-6 font-mono text-slate-800">
                {formatInZone(time, timezone)}
              </td>
              <td className="py-0.5 font-mono text-slate-600">{formatInZone(time, "UTC")}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** Create, change, pause, and start schedules (`Spec 03 FR-18`). */
export function SchedulesPanel({
  user,
  onShowActivity,
}: {
  user: UserDto;
  onShowActivity: (target: ActivityTarget) => void;
}): React.JSX.Element {
  const [schedules, setSchedules] = useState<ScheduleDto[]>([]);
  const [pipelines, setPipelines] = useState<SyncPipelineDto[]>([]);
  const [projects, setProjects] = useState<DbtProjectRefDto[]>([]);
  const [owners, setOwners] = useState<UserRefDto[]>([]);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<StructuredError | null>(null);

  const [editing, setEditing] = useState<ScheduleDto | null>(null);
  const [draft, setDraft] = useState<Draft>(() => emptyDraft(user));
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
      const [nextSchedules, nextPipelines, nextProjects, nextOwners] = await Promise.all([
        listSchedules(),
        listSyncPipelines(),
        listDbtProjects(),
        listOwners(),
      ]);
      setSchedules(nextSchedules);
      setPipelines(nextPipelines);
      setProjects(nextProjects);
      setOwners(nextOwners);
    } catch (cause) {
      setLoadError(toStructuredError(cause));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  function change(fields: Partial<Draft>): void {
    setDraft((old) => ({ ...old, ...fields }));
  }

  function closeForm(): void {
    setEditing(null);
    setDraft(emptyDraft(user));
    setSaveError(null);
  }

  async function onSubmit(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    setSaving(true);
    setSaveError(null);
    setActionError(null);
    setNotice(null);
    try {
      const saved =
        editing === null
          ? await createSchedule(toInput(draft))
          : await updateSchedule(editing.id, toInput(draft));
      closeForm();
      setNotice(`${editing === null ? "Created" : "Saved"} schedule "${saved.name}".`);
      await refresh();
    } catch (cause) {
      setSaveError(toStructuredError(cause));
    } finally {
      setSaving(false);
    }
  }

  async function act(
    schedule: ScheduleDto,
    action: () => Promise<unknown>,
    done: string,
  ): Promise<void> {
    setBusyId(schedule.id);
    setActionError(null);
    setNotice(null);
    try {
      await action();
      setNotice(`${done} schedule "${schedule.name}".`);
      await refresh();
    } catch (cause) {
      setActionError(toStructuredError(cause));
    } finally {
      setBusyId(null);
    }
  }

  // The current owner stays selectable after they were disabled.
  const ownerOptions = [...(owners.length > 0 ? owners : [user])];
  if (editing !== null && !ownerOptions.some((o) => o.id === editing.owner.id)) {
    ownerOptions.push(editing.owner);
  }
  const pipelineName = (id: string) => pipelines.find((p) => p.id === id)?.name ?? id;
  const projectName = (id: string) => projects.find((p) => p.id === id)?.name ?? id;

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
        aria-labelledby="schedule-form-heading"
        className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
      >
        <h2 id="schedule-form-heading" className="text-base font-semibold text-slate-900">
          {editing === null ? "Create schedule" : `Edit schedule ${editing.name}`}
        </h2>
        <p className="mb-4 mt-0.5 text-xs text-slate-500">
          All selected syncs run first. dbt starts when every sync has succeeded.
        </p>
        <form
          noValidate
          className="flex flex-col gap-4"
          onSubmit={(event) => {
            void onSubmit(event);
          }}
        >
          <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
            <div className="flex flex-col gap-1">
              <label htmlFor="schedule-name" className={labelClass}>Schedule name</label>
              <input
                id="schedule-name"
                value={draft.name}
                onChange={(e) => change({ name: e.target.value })}
                placeholder="Nightly sales"
                className={fieldClass}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="schedule-cron" className={labelClass}>Cron expression</label>
              <input
                id="schedule-cron"
                aria-describedby="schedule-cron-hint"
                value={draft.cron}
                onChange={(e) => change({ cron: e.target.value })}
                className={`${fieldClass} font-mono`}
              />
              <p id="schedule-cron-hint" className="text-xs text-slate-500">
                Minute, hour, day, month, weekday
              </p>
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="schedule-timezone" className={labelClass}>Time zone</label>
              <input
                id="schedule-timezone"
                list="schedule-timezones"
                value={draft.timezone}
                onChange={(e) => change({ timezone: e.target.value })}
                className={fieldClass}
              />
              <datalist id="schedule-timezones">
                {TIME_ZONES.map((zone) => (
                  <option key={zone} value={zone} />
                ))}
              </datalist>
            </div>
          </div>

          <Upcoming cron={draft.cron} timezone={draft.timezone} />

          <fieldset className="rounded-md border border-slate-200 p-3">
            <legend className={`px-1 ${labelClass}`}>Sync pipelines</legend>
            {pipelines.length === 0 ? (
              <p className="text-xs text-slate-500">No sync pipelines yet.</p>
            ) : (
              <div className="flex max-h-48 flex-wrap gap-x-5 gap-y-1.5 overflow-y-auto">
                {pipelines.map((p) => (
                  <label key={p.id} className="flex items-center gap-2 text-sm text-slate-800">
                    <input
                      type="checkbox"
                      checked={draft.syncPipelineIds.includes(p.id)}
                      onChange={(e) =>
                        change({
                          syncPipelineIds: e.target.checked
                            ? [...draft.syncPipelineIds, p.id]
                            : draft.syncPipelineIds.filter((id) => id !== p.id),
                        })
                      }
                    />
                    {p.name}
                  </label>
                ))}
              </div>
            )}
          </fieldset>

          <div className="grid grid-cols-1 gap-3 md:grid-cols-4">
            <div className="flex flex-col gap-1">
              <label htmlFor="schedule-dbt" className={labelClass}>dbt project</label>
              <select
                id="schedule-dbt"
                value={draft.dbtProjectId}
                onChange={(e) => change({ dbtProjectId: e.target.value })}
                className={fieldClass}
              >
                <option value="">No dbt run</option>
                {projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name}
                  </option>
                ))}
              </select>
            </div>
            {draft.dbtProjectId !== "" && (
              <>
                <div className="flex flex-col gap-1">
                  <label htmlFor="schedule-dbt-command" className={labelClass}>dbt command</label>
                  <select
                    id="schedule-dbt-command"
                    value={draft.dbtCommand}
                    onChange={(e) =>
                      change({ dbtCommand: e.target.value as Draft["dbtCommand"] })
                    }
                    className={fieldClass}
                  >
                    <option value="build">build</option>
                    <option value="run">run</option>
                    <option value="test">test</option>
                  </select>
                </div>
                <div className="flex flex-col gap-1">
                  <label htmlFor="schedule-dbt-select" className={labelClass}>
                    dbt select (optional)
                  </label>
                  <input
                    id="schedule-dbt-select"
                    value={draft.dbtSelect}
                    onChange={(e) => change({ dbtSelect: e.target.value })}
                    placeholder="tag:nightly"
                    className={fieldClass}
                  />
                </div>
                <div className="flex flex-col gap-1">
                  <label htmlFor="schedule-dbt-exclude" className={labelClass}>
                    dbt exclude (optional)
                  </label>
                  <input
                    id="schedule-dbt-exclude"
                    value={draft.dbtExclude}
                    onChange={(e) => change({ dbtExclude: e.target.value })}
                    className={fieldClass}
                  />
                </div>
              </>
            )}
          </div>

          <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
            <div className="flex flex-col gap-1 md:col-span-2">
              <label htmlFor="schedule-description" className={labelClass}>Description</label>
              <textarea
                id="schedule-description"
                rows={2}
                maxLength={2000}
                value={draft.description}
                onChange={(e) => change({ description: e.target.value })}
                className={fieldClass}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor="schedule-owner" className={labelClass}>Owner</label>
              <select
                id="schedule-owner"
                value={draft.ownerId}
                onChange={(e) => change({ ownerId: e.target.value })}
                className={fieldClass}
              >
                {ownerOptions.map((o) => (
                  <option key={o.id} value={o.id}>
                    {o.name}
                  </option>
                ))}
              </select>
            </div>
          </div>

          <div className="flex flex-wrap items-end gap-x-6 gap-y-3">
            <label className="flex items-center gap-2 py-1.5 text-sm text-slate-800">
              <input
                type="checkbox"
                checked={draft.alertsEnabled}
                onChange={(e) => change({ alertsEnabled: e.target.checked })}
              />
              Send alerts
            </label>
            {draft.alertsEnabled && (
              <div className="flex flex-col gap-1">
                <label htmlFor="schedule-late" className={labelClass}>
                  Also when still running after (minutes, optional)
                </label>
                <input
                  id="schedule-late"
                  type="number"
                  min={1}
                  max={1440}
                  value={draft.lateAfterMinutes}
                  onChange={(e) => change({ lateAfterMinutes: e.target.value })}
                  className={fieldClass}
                />
              </div>
            )}
          </div>

          {saveError !== null && <ErrorAlert error={saveError} />}
          <div className="flex gap-2">
            <button
              type="submit"
              disabled={saving}
              className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-semibold text-white shadow-sm hover:bg-indigo-700 disabled:opacity-60"
            >
              {saving ? "Saving…" : editing === null ? "Create schedule" : "Save changes"}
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
        aria-labelledby="schedule-list-heading"
        className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
      >
        <div className="mb-4 flex items-center justify-between gap-3">
          <h2 id="schedule-list-heading" className="text-base font-semibold text-slate-900">
            Schedules ({schedules.length})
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
        {loadError !== null && (
          <div className="mb-3">
            <ErrorAlert error={loadError} />
          </div>
        )}
        {schedules.length === 0 && loadError === null && !loading && (
          <p className="text-sm text-slate-600">No schedules yet.</p>
        )}
        <ul className="flex flex-col gap-4">
          {schedules.map((s) => {
            const busy = busyId === s.id;
            return (
              <li
                key={s.id}
                aria-label={s.name}
                className="flex flex-wrap items-start justify-between gap-3 rounded-md border border-slate-200 p-4"
              >
                <div className="min-w-0 flex-1 space-y-1 text-xs text-slate-500">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-sm font-semibold text-slate-900">{s.name}</span>
                    <span className="rounded bg-slate-100 px-2 py-0.5 font-mono text-slate-700">
                      {s.cron}
                    </span>
                    <span>{s.timezone}</span>
                    {s.paused && (
                      <span className="rounded-full bg-amber-50 px-2 py-0.5 font-semibold text-amber-800 ring-1 ring-amber-200">
                        Paused
                      </span>
                    )}
                    {!s.alertsEnabled && (
                      <span className="rounded-full bg-slate-100 px-2 py-0.5 font-semibold text-slate-700 ring-1 ring-slate-200">
                        Alerts off
                      </span>
                    )}
                  </div>
                  <p className="break-words text-slate-700">
                    {[
                      ...s.syncPipelineIds.map(pipelineName),
                      ...(s.dbt === null
                        ? []
                        : [`dbt ${s.dbt.command} ${projectName(s.dbt.projectId)}`]),
                    ].join(", ")}
                  </p>
                  {s.description !== "" && (
                    <p className="whitespace-pre-wrap break-words text-slate-700">
                      {s.description}
                    </p>
                  )}
                  <p>
                    Next run:{" "}
                    <span className="text-slate-700">
                      {s.nextFireAt === null
                        ? "none while paused"
                        : `${formatInZone(s.nextFireAt, s.timezone)} (${formatInZone(s.nextFireAt, "UTC")} UTC)`}
                    </span>
                  </p>
                  <p className="flex flex-wrap items-center gap-2">
                    Last run:{" "}
                    {s.lastFire === null ? (
                      "never"
                    ) : (
                      <>
                        <RunStatusBadge status={s.lastFire.status} />
                        <span className="text-slate-700">
                          {formatInZone(s.lastFire.scheduledFor, s.timezone)}
                        </span>
                      </>
                    )}
                  </p>
                  <p>
                    Owner:{" "}
                    <span className="text-slate-700">
                      {s.owner.name}
                      {s.owner.disabled && " (Disabled)"}
                    </span>
                  </p>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      void act(s, () => runSchedule(s.id), "Started");
                    }}
                    className="rounded-md border border-indigo-300 bg-indigo-50 px-3 py-1 text-xs font-semibold text-indigo-700 hover:bg-indigo-100 disabled:opacity-60"
                  >
                    Run now
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      void act(
                        s,
                        () => updateSchedule(s.id, { paused: !s.paused }),
                        s.paused ? "Resumed" : "Paused",
                      );
                    }}
                    className={buttonClass}
                  >
                    {s.paused ? "Resume" : "Pause"}
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => {
                      setEditing(s);
                      setDraft(toDraft(s));
                      setSaveError(null);
                      document.getElementById("schedule-name")?.focus();
                    }}
                    className={buttonClass}
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    onClick={() => onShowActivity({ id: s.id, name: s.name, kind: "schedule" })}
                    className={buttonClass}
                  >
                    History
                  </button>
                  {confirmDeleteId === s.id ? (
                    <>
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => {
                          setConfirmDeleteId(null);
                          if (editing?.id === s.id) closeForm();
                          void act(s, () => deleteSchedule(s.id), "Deleted");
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
                        Cancel
                      </button>
                    </>
                  ) : (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => setConfirmDeleteId(s.id)}
                      className="rounded-md border border-red-200 bg-white px-3 py-1 text-xs font-medium text-red-700 hover:bg-red-50 disabled:opacity-60"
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
    </div>
  );
}
