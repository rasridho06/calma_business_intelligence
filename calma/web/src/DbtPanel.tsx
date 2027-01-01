// dbt Projects, Bundle/Artifact Import, Runs & Warehouse Contract Checks
// (Spec 02 M3b: FR-15 (1), FR-15 (3, contracts), AC-12 without column drawer).
import { useCallback, useEffect, useRef, useState } from "react";
import type { FormEvent } from "react";

import {
  cancelDbtRun,
  createDbtProject,
  deleteDbtProject,
  getDbtRun,
  getDbtRuntime,
  importDbtArtifacts,
  listContractChecks,
  listDbtNodes,
  listDbtProjectDetails,
  listDbtRuns,
  runContractCheck,
  triggerDbtRun,
  updateDbtProject,
  uploadDbtBundle,
} from "./api";
import type {
  ActivityTarget,
  ConnectorDto,
  ContractCheckRunDto,
  DbtCommand,
  DbtNodeDto,
  DbtProjectDto,
  DbtRunDetailDto,
  DbtRunSummaryDto,
  DbtRuntimeStatusDto,
  DbtSourceMode,
  UserDto,
} from "./api";
import { buttonClass, fieldClass, labelClass } from "./SchedulesPanel";
import { ErrorAlert, RunStatusBadge, toStructuredError } from "./SyncPipelinesPanel";
import type { StructuredError } from "./SyncPipelinesPanel";

const RUN_COMMANDS: Exclude<DbtCommand, "artifact_import">[] = [
  "parse",
  "compile",
  "run",
  "test",
  "build",
  "seed",
];

const NODE_FILTERS: ("all" | DbtNodeDto["resourceType"])[] = [
  "all",
  "model",
  "source",
  "seed",
  "snapshot",
  "test",
];

const NODE_RESULT_TONE: Record<string, string> = {
  success: "bg-emerald-100 text-emerald-800 ring-emerald-300",
  pass: "bg-emerald-100 text-emerald-800 ring-emerald-300",
  warn: "bg-amber-100 text-amber-800 ring-amber-300",
  error: "bg-red-100 text-red-800 ring-red-300",
  fail: "bg-red-100 text-red-800 ring-red-300",
  skipped: "bg-slate-100 text-slate-700 ring-slate-300",
};

const POLL_MS = 2_000;

export function ContractResultView({ run }: { run: ContractCheckRunDto }): React.JSX.Element {
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-2 text-xs">
        <span
          className={`rounded-full px-2 py-0.5 font-semibold ring-1 ${
            run.passed
              ? "bg-emerald-100 text-emerald-800 ring-emerald-300"
              : "bg-red-100 text-red-800 ring-red-300"
          }`}
        >
          {run.passed ? "PASSED" : "VIOLATED"}
        </span>
        <span className="text-slate-600">
          {run.rowCountChecked.toLocaleString("en-US")} row(s) checked · {run.elapsedMs} ms ·{" "}
          {new Date(run.checkedAt).toLocaleString()}
        </span>
      </div>
      {run.violations.length > 0 && (
        <div className="overflow-x-auto">
          <table aria-label="Contract violations" className="w-full text-left text-xs">
            <thead className="text-slate-600">
              <tr>
                <th className="py-1 pr-3 font-medium">Column</th>
                <th className="py-1 pr-3 font-medium">Rule</th>
                <th className="py-1 pr-3 font-medium">Expected</th>
                <th className="py-1 pr-3 font-medium">Actual</th>
                <th className="py-1 font-medium">Violations</th>
              </tr>
            </thead>
            <tbody>
              {run.violations.map((v, idx) => (
                <tr key={`${v.rule}:${v.column ?? ""}:${idx}`} className="border-t border-slate-100">
                  <td className="py-1 pr-3 font-mono text-slate-800">{v.column ?? "—"}</td>
                  <td className="py-1 pr-3 font-mono text-red-800">{v.rule}</td>
                  <td className="py-1 pr-3 text-slate-700">{v.expected}</td>
                  <td className="py-1 pr-3 text-slate-700">{v.actual}</td>
                  <td className="py-1 text-slate-900">{v.violationCount.toLocaleString("en-US")}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

function NodeResultBadge({ status }: { status: string }): React.JSX.Element {
  const tone = NODE_RESULT_TONE[status] ?? "bg-slate-100 text-slate-700 ring-slate-300";
  return (
    <span className={`inline-flex rounded-full px-2 py-0.5 text-xs font-semibold ring-1 ${tone}`}>
      {status}
    </span>
  );
}

export function DbtPanel({
  user,
  connectors,
  onShowActivity,
}: {
  user: UserDto;
  connectors: ConnectorDto[];
  onShowActivity: (target: ActivityTarget) => void;
}): React.JSX.Element {
  const isAdmin = user.role === "admin";
  const targetConnectors = connectors.filter(
    (c) => c.type === "postgres" || c.type === "clickhouse",
  );

  const [runtime, setRuntime] = useState<DbtRuntimeStatusDto | null>(null);
  const [runtimeLoading, setRuntimeLoading] = useState(true);
  const [projects, setProjects] = useState<DbtProjectDto[]>([]);
  const [projectsLoading, setProjectsLoading] = useState(true);
  const [error, setError] = useState<StructuredError | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [pendingDeleteId, setPendingDeleteId] = useState<string | null>(null);
  const [formOpen, setFormOpen] = useState(false);
  const [editing, setEditing] = useState<DbtProjectDto | null>(null);

  const [formName, setFormName] = useState("");
  const [formMode, setFormMode] = useState<DbtSourceMode>("managed_bundle");
  const [formLocalPath, setFormLocalPath] = useState("");
  const [formConnectorId, setFormConnectorId] = useState("");
  const [formSchema, setFormSchema] = useState("analytics");
  const [formThreads, setFormThreads] = useState("4");
  const [formTimeout, setFormTimeout] = useState("600");
  const [formDesc, setFormDesc] = useState("");
  const [formAllowNet, setFormAllowNet] = useState(false);
  const [saving, setSaving] = useState(false);

  const [nodes, setNodes] = useState<DbtNodeDto[]>([]);
  const [nodeFilter, setNodeFilter] = useState<"all" | DbtNodeDto["resourceType"]>("all");
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [runs, setRuns] = useState<DbtRunSummaryDto[]>([]);
  const [inspectedRun, setInspectedRun] = useState<DbtRunDetailDto | null>(null);
  const [contractRuns, setContractRuns] = useState<ContractCheckRunDto[]>([]);
  const [contractBusy, setContractBusy] = useState(false);
  const [contractError, setContractError] = useState<StructuredError | null>(null);

  const [bundleFile, setBundleFile] = useState<File | null>(null);
  const [manifestFile, setManifestFile] = useState<File | null>(null);
  const [runResultsFile, setRunResultsFile] = useState<File | null>(null);
  const [uploading, setUploading] = useState(false);

  const [command, setCommand] = useState<Exclude<DbtCommand, "artifact_import">>("build");
  const [selectExpr, setSelectExpr] = useState("");
  const [excludeExpr, setExcludeExpr] = useState("");
  const [fullRefresh, setFullRefresh] = useState(false);
  const [runTimeout, setRunTimeout] = useState("");
  const [triggering, setTriggering] = useState(false);

  const bundleInputRef = useRef<HTMLInputElement>(null);
  const manifestInputRef = useRef<HTMLInputElement>(null);
  const resultsInputRef = useRef<HTMLInputElement>(null);
  const projectReqSeq = useRef(0);

  const selectedProject = projects.find((p) => p.id === selectedId) ?? null;

  const refreshRuntime = useCallback(async () => {
    setRuntimeLoading(true);
    try {
      setRuntime(await getDbtRuntime());
    } catch (cause) {
      setError(toStructuredError(cause));
    } finally {
      setRuntimeLoading(false);
    }
  }, []);

  const refreshProjects = useCallback(async () => {
    setProjectsLoading(true);
    try {
      const list = await listDbtProjectDetails();
      setProjects(list);
      setSelectedId((prev) =>
        prev !== null && list.some((p) => p.id === prev) ? prev : (list[0]?.id ?? null),
      );
    } catch (cause) {
      setError(toStructuredError(cause));
    } finally {
      setProjectsLoading(false);
    }
  }, []);

  const refreshProjectDetails = useCallback(async (projectId: string) => {
    const seq = ++projectReqSeq.current;
    try {
      const [nextNodes, nextRuns] = await Promise.all([
        listDbtNodes(projectId),
        listDbtRuns(projectId, 20),
      ]);
      if (seq !== projectReqSeq.current) {
        return;
      }
      setNodes(nextNodes);
      setRuns(nextRuns);
      setSelectedNodeId((prev) =>
        prev !== null && nextNodes.some((n) => n.uniqueId === prev) ? prev : null,
      );
    } catch (cause) {
      if (seq === projectReqSeq.current) {
        setError(toStructuredError(cause));
      }
    }
  }, []);

  useEffect(() => {
    void refreshRuntime();
    void refreshProjects();
  }, [refreshRuntime, refreshProjects]);

  useEffect(() => {
    setInspectedRun(null);
    setSelectedNodeId(null);
    setContractRuns([]);
    setContractError(null);
    if (selectedId === null) {
      setNodes([]);
      setRuns([]);
      return;
    }
    void refreshProjectDetails(selectedId);
  }, [selectedId, refreshProjectDetails]);

  const hasActiveRun = runs.some((r) => r.status === "queued" || r.status === "running");

  const inspectedRunRef = useRef<DbtRunDetailDto | null>(null);
  inspectedRunRef.current = inspectedRun;

  useEffect(() => {
    if (selectedId === null || !hasActiveRun) {
      return;
    }
    const timer = window.setInterval(() => {
      void refreshProjectDetails(selectedId);
      const current = inspectedRunRef.current;
      if (current !== null && (current.status === "queued" || current.status === "running")) {
        void getDbtRun(current.id)
          .then(setInspectedRun)
          .catch(() => {});
      }
    }, POLL_MS);
    return () => window.clearInterval(timer);
  }, [selectedId, hasActiveRun, refreshProjectDetails]);

  useEffect(() => {
    if (selectedProject === null || selectedNodeId === null) {
      setContractRuns([]);
      return;
    }
    const node = nodes.find((n) => n.uniqueId === selectedNodeId);
    if (!node || !["model", "seed", "snapshot"].includes(node.resourceType)) {
      setContractRuns([]);
      return;
    }
    let stale = false;
    setContractError(null);
    listContractChecks("dbt_model", `${selectedProject.id}:${node.uniqueId}`, 10).then(
      (list) => {
        if (!stale) {
          setContractRuns(list);
        }
      },
      (cause: unknown) => {
        if (!stale) {
          setContractError(toStructuredError(cause));
        }
      },
    );
    return () => {
      stale = true;
    };
  }, [selectedProject, selectedNodeId, nodes]);

  function openCreate(): void {
    setEditing(null);
    setFormName("");
    setFormMode("managed_bundle");
    setFormLocalPath("");
    setFormConnectorId(targetConnectors[0]?.id ?? "");
    setFormSchema("analytics");
    setFormThreads("4");
    setFormTimeout("600");
    setFormDesc("");
    setFormAllowNet(false);
    setFormOpen(true);
    setError(null);
  }

  function openEdit(project: DbtProjectDto): void {
    setEditing(project);
    setFormName(project.name);
    setFormMode(project.sourceMode);
    setFormLocalPath(project.localPath ?? "");
    setFormConnectorId(project.targetConnectorId);
    setFormSchema(project.targetSchema);
    setFormThreads(String(project.threads));
    setFormTimeout(String(project.timeoutSecs));
    setFormDesc(project.description);
    setFormAllowNet(project.allowNetworkPackages);
    setFormOpen(true);
    setError(null);
  }

  async function onSaveProject(event: FormEvent): Promise<void> {
    event.preventDefault();
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const threads = Number(formThreads);
      const timeoutSecs = Number(formTimeout);
      if (editing === null) {
        const created = await createDbtProject({
          name: formName.trim(),
          sourceMode: formMode,
          ...(formMode === "local_path" ? { localPath: formLocalPath.trim() } : {}),
          targetConnectorId: formConnectorId,
          targetSchema: formSchema.trim(),
          threads,
          timeoutSecs,
          description: formDesc,
          ...(isAdmin ? { allowNetworkPackages: formAllowNet } : {}),
        });
        setFormOpen(false);
        setSelectedId(created.id);
        setNotice(`Created dbt project “${created.name}”.`);
      } else {
        const updated = await updateDbtProject(editing.id, {
          name: formName.trim(),
          ...(editing.sourceMode === "local_path" && isAdmin
            ? { localPath: formLocalPath.trim() }
            : {}),
          targetConnectorId: formConnectorId,
          targetSchema: formSchema.trim(),
          threads,
          timeoutSecs,
          description: formDesc,
          ...(isAdmin ? { allowNetworkPackages: formAllowNet } : {}),
        });
        setFormOpen(false);
        setNotice(`Updated dbt project “${updated.name}”.`);
      }
      await refreshProjects();
    } catch (cause) {
      setError(toStructuredError(cause));
    } finally {
      setSaving(false);
    }
  }

  async function onDeleteProject(id: string): Promise<void> {
    setError(null);
    setNotice(null);
    try {
      await deleteDbtProject(id);
      setPendingDeleteId(null);
      setNotice("Deleted dbt project.");
      await refreshProjects();
    } catch (cause) {
      setError(toStructuredError(cause));
    }
  }

  async function onUploadBundle(event: FormEvent): Promise<void> {
    event.preventDefault();
    if (selectedProject === null || bundleFile === null) {
      return;
    }
    setUploading(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await uploadDbtBundle(selectedProject.id, bundleFile);
      setBundleFile(null);
      if (bundleInputRef.current) bundleInputRef.current.value = "";
      setNotice(
        `Uploaded bundle for “${updated.name}” (hash ${updated.bundleHash?.slice(0, 12) ?? "—"}).`,
      );
      await refreshProjects();
    } catch (cause) {
      setError(toStructuredError(cause));
    } finally {
      setUploading(false);
    }
  }

  async function onImportArtifacts(event: FormEvent): Promise<void> {
    event.preventDefault();
    if (selectedProject === null || manifestFile === null) {
      return;
    }
    setUploading(true);
    setError(null);
    setNotice(null);
    try {
      const run = await importDbtArtifacts(selectedProject.id, manifestFile, runResultsFile);
      setManifestFile(null);
      setRunResultsFile(null);
      if (manifestInputRef.current) manifestInputRef.current.value = "";
      if (resultsInputRef.current) resultsInputRef.current.value = "";
      setNotice(`Imported dbt artifacts as run #${run.runSeq} (${run.status}).`);
      await Promise.all([refreshProjects(), refreshProjectDetails(selectedProject.id)]);
    } catch (cause) {
      setError(toStructuredError(cause));
    } finally {
      setUploading(false);
    }
  }

  async function onTriggerRun(event: FormEvent): Promise<void> {
    event.preventDefault();
    if (selectedProject === null) {
      return;
    }
    setTriggering(true);
    setError(null);
    setNotice(null);
    try {
      const parsedTimeout = runTimeout.trim() === "" ? undefined : Number(runTimeout);
      const run = await triggerDbtRun(selectedProject.id, {
        command,
        ...(selectExpr.trim() !== "" ? { select: selectExpr.trim() } : {}),
        ...(excludeExpr.trim() !== "" ? { exclude: excludeExpr.trim() } : {}),
        ...(command === "run" || command === "build" ? { fullRefresh } : {}),
        ...(parsedTimeout !== undefined ? { timeoutSecs: parsedTimeout } : {}),
      });
      setNotice(`Queued dbt ${run.command} run #${run.runSeq} (${run.status}).`);
      await Promise.all([refreshProjects(), refreshProjectDetails(selectedProject.id)]);
      const detail = await getDbtRun(run.id);
      setInspectedRun(detail);
    } catch (cause) {
      setError(toStructuredError(cause));
    } finally {
      setTriggering(false);
    }
  }

  async function onInspectRun(runId: string): Promise<void> {
    setError(null);
    try {
      setInspectedRun(await getDbtRun(runId));
    } catch (cause) {
      setError(toStructuredError(cause));
    }
  }

  async function onCancelRun(runId: string): Promise<void> {
    setError(null);
    try {
      const updated = await cancelDbtRun(runId);
      setNotice(`Cancellation requested for run #${updated.runSeq} (${updated.status}).`);
      if (selectedProject !== null) {
        await refreshProjectDetails(selectedProject.id);
      }
      if (inspectedRun?.id === runId) {
        setInspectedRun(await getDbtRun(runId));
      }
    } catch (cause) {
      setError(toStructuredError(cause));
    }
  }

  async function onCheckContract(node: DbtNodeDto): Promise<void> {
    if (selectedProject === null) {
      return;
    }
    setContractBusy(true);
    setContractError(null);
    try {
      const targetId = `${selectedProject.id}:${node.uniqueId}`;
      const result = await runContractCheck("dbt_model", targetId);
      setContractRuns((prev) => [result, ...prev]);
      setNotice(
        `Contract check for ${node.name}: ${result.passed ? "PASSED" : "VIOLATED"} (${result.violations.length} violation(s)).`,
      );
    } catch (cause) {
      setContractError(toStructuredError(cause));
    } finally {
      setContractBusy(false);
    }
  }

  const visibleNodes =
    nodeFilter === "all" ? nodes : nodes.filter((n) => n.resourceType === nodeFilter);
  const selectedNode = nodes.find((n) => n.uniqueId === selectedNodeId) ?? null;
  const connectorName = (id: string): string =>
    connectors.find((c) => c.id === id)?.name ?? id;

  return (
    <section
      aria-label="dbt projects"
      className="flex flex-col gap-5 rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="text-base font-semibold text-slate-900">dbt Transforms & Contracts</h2>
          <p className="mt-1 text-sm text-slate-600">
            Manage dbt projects, upload bundles or pre-built artifacts, run commands, inspect logs,
            and verify warehouse data contracts.
          </p>
        </div>
        <div className="flex flex-wrap gap-2">
          <button
            type="button"
            onClick={() => void refreshRuntime()}
            disabled={runtimeLoading}
            className={buttonClass}
          >
            Check runtime
          </button>
          <button
            type="button"
            onClick={openCreate}
            className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white shadow-sm hover:bg-indigo-700"
          >
            New dbt project
          </button>
        </div>
      </div>

      {/* Runtime status banner (FR-3, FR-15(1)) */}
      <div
        role="status"
        className={`rounded-md border px-3.5 py-2.5 text-xs ${
          runtime?.available
            ? "border-emerald-200 bg-emerald-50 text-emerald-900"
            : "border-amber-200 bg-amber-50 text-amber-900"
        }`}
      >
        {runtimeLoading && runtime === null && <span>Checking dbt Python runtime…</span>}
        {runtime !== null && (
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
            <span className="font-semibold">
              dbt runtime: {runtime.available ? "Available" : "Unavailable"}
            </span>
            <span>Mode: {runtime.mode}</span>
            {runtime.offlineMode && <span>Offline mode</span>}
            {runtime.pythonVersion !== null && <span>Python {runtime.pythonVersion}</span>}
            {runtime.dbtCoreVersion !== null && <span>dbt-core {runtime.dbtCoreVersion}</span>}
            <span>
              Adapters:{" "}
              {runtime.installedAdapters.length > 0
                ? runtime.installedAdapters.join(", ")
                : "none"}
            </span>
            {!runtime.available && (
              <span>
                Artifact import and contract checks still work without Python.
                {runtime.lastError ? ` Details: ${runtime.lastError}` : ""}
              </span>
            )}
          </div>
        )}
      </div>

      {error !== null && <ErrorAlert error={error} />}
      {notice !== null && (
        <p
          role="status"
          className="rounded-md border border-indigo-200 bg-indigo-50 px-3 py-2 text-xs text-indigo-900"
        >
          {notice}
        </p>
      )}

      {/* Create / Edit form */}
      {formOpen && (
        <form
          onSubmit={(e) => void onSaveProject(e)}
          className="flex flex-col gap-3 rounded-md border border-slate-200 bg-slate-50 p-4"
        >
          <h3 className="text-sm font-semibold text-slate-900">
            {editing === null ? "Create dbt project" : `Edit “${editing.name}”`}
          </h3>
          {targetConnectors.length === 0 && (
            <p className="rounded border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-800">
              dbt projects require a PostgreSQL or ClickHouse connector. Create one in Connectors
              first.
            </p>
          )}
          <div className="grid gap-3 md:grid-cols-2">
            <label className="flex flex-col gap-1">
              <span className={labelClass}>Name</span>
              <input
                required
                value={formName}
                onChange={(e) => setFormName(e.target.value)}
                className={fieldClass}
              />
            </label>
            <label className="flex flex-col gap-1">
              <span className={labelClass}>Source mode</span>
              <select
                value={formMode}
                disabled={editing !== null}
                onChange={(e) => setFormMode(e.target.value as DbtSourceMode)}
                className={fieldClass}
              >
                <option value="managed_bundle">Managed bundle (.tar.gz / .zip)</option>
                {isAdmin && <option value="local_path">Local path (admin only)</option>}
              </select>
            </label>
            {formMode === "local_path" && (
              <label className="flex flex-col gap-1 md:col-span-2">
                <span className={labelClass}>Local project path</span>
                <input
                  required
                  value={formLocalPath}
                  onChange={(e) => setFormLocalPath(e.target.value)}
                  placeholder="/path/under/CALMA_DBT_PROJECTS_ROOT"
                  className={fieldClass}
                />
              </label>
            )}
            <label className="flex flex-col gap-1">
              <span className={labelClass}>Target connector</span>
              <select
                required
                value={formConnectorId}
                onChange={(e) => setFormConnectorId(e.target.value)}
                className={fieldClass}
              >
                <option value="">Select connector…</option>
                {targetConnectors.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.name} ({c.type})
                  </option>
                ))}
              </select>
            </label>
            <label className="flex flex-col gap-1">
              <span className={labelClass}>Target schema</span>
              <input
                required
                value={formSchema}
                onChange={(e) => setFormSchema(e.target.value)}
                className={fieldClass}
              />
            </label>
            <label className="flex flex-col gap-1">
              <span className={labelClass}>Threads (1–8)</span>
              <input
                type="number"
                min={1}
                max={8}
                required
                value={formThreads}
                onChange={(e) => setFormThreads(e.target.value)}
                className={fieldClass}
              />
            </label>
            <label className="flex flex-col gap-1">
              <span className={labelClass}>Timeout (seconds, 1–3600)</span>
              <input
                type="number"
                min={1}
                max={3600}
                required
                value={formTimeout}
                onChange={(e) => setFormTimeout(e.target.value)}
                className={fieldClass}
              />
            </label>
            <label className="flex flex-col gap-1 md:col-span-2">
              <span className={labelClass}>Description (optional)</span>
              <input
                value={formDesc}
                onChange={(e) => setFormDesc(e.target.value)}
                className={fieldClass}
              />
            </label>
            {isAdmin && (
              <label className="flex items-center gap-2 text-xs text-slate-700 md:col-span-2">
                <input
                  type="checkbox"
                  checked={formAllowNet}
                  onChange={(e) => setFormAllowNet(e.target.checked)}
                />
                Allow network packages (`dbt deps`) when offline mode is disabled
              </label>
            )}
          </div>
          <div className="flex justify-end gap-2">
            <button type="button" onClick={() => setFormOpen(false)} className={buttonClass}>
              Cancel
            </button>
            <button
              type="submit"
              disabled={saving || targetConnectors.length === 0}
              className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-60"
            >
              {saving ? "Saving…" : editing === null ? "Create project" : "Save changes"}
            </button>
          </div>
        </form>
      )}

      {/* Projects list */}
      {projectsLoading && projects.length === 0 ? (
        <p className="text-sm text-slate-600">Loading dbt projects…</p>
      ) : projects.length === 0 ? (
        <p className="rounded-md border border-dashed border-slate-300 p-4 text-sm text-slate-600">
          No dbt projects yet. Click “New dbt project” to register one.
        </p>
      ) : (
        <div className="overflow-x-auto">
          <table aria-label="dbt projects list" className="w-full text-left text-sm">
            <thead className="text-xs text-slate-600">
              <tr>
                <th className="py-1.5 pr-3 font-medium">Project</th>
                <th className="py-1.5 pr-3 font-medium">Target</th>
                <th className="py-1.5 pr-3 font-medium">Source</th>
                <th className="py-1.5 pr-3 font-medium">Nodes</th>
                <th className="py-1.5 pr-3 font-medium">Last run</th>
                <th className="py-1.5 font-medium">Actions</th>
              </tr>
            </thead>
            <tbody>
              {projects.map((p) => {
                const active = p.id === selectedId;
                return (
                  <tr
                    key={p.id}
                    className={`border-t border-slate-100 ${active ? "bg-indigo-50/40" : ""}`}
                  >
                    <td className="py-2 pr-3">
                      <button
                        type="button"
                        aria-pressed={active}
                        onClick={() => setSelectedId(p.id)}
                        className="font-semibold text-indigo-700 hover:underline"
                      >
                        {p.name}
                      </button>
                      {p.dbtProjectName && (
                        <div className="text-xs text-slate-500">{p.dbtProjectName}</div>
                      )}
                    </td>
                    <td className="py-2 pr-3 text-xs text-slate-700">
                      {connectorName(p.targetConnectorId)} ({p.targetConnectorType}) ·{" "}
                      <span className="font-mono">{p.targetSchema}</span>
                    </td>
                    <td className="py-2 pr-3 text-xs text-slate-700">
                      {p.sourceMode}
                      {p.bundleHash && (
                        <div className="font-mono text-slate-500">
                          {p.bundleHash.slice(0, 12)}
                        </div>
                      )}
                    </td>
                    <td className="py-2 pr-3 text-xs text-slate-700">{p.nodeCount}</td>
                    <td className="py-2 pr-3 text-xs">
                      {p.lastRunStatus ? (
                        <RunStatusBadge status={p.lastRunStatus} />
                      ) : (
                        <span className="text-slate-500">never</span>
                      )}
                    </td>
                    <td className="py-2">
                      <div className="flex flex-wrap gap-1.5">
                        <button type="button" onClick={() => openEdit(p)} className={buttonClass}>
                          Edit
                        </button>
                        <button
                          type="button"
                          onClick={() =>
                            onShowActivity({ id: p.id, name: p.name, kind: "process" })
                          }
                          className={buttonClass}
                        >
                          Activity
                        </button>
                        {pendingDeleteId !== p.id ? (
                          <button
                            type="button"
                            onClick={() => setPendingDeleteId(p.id)}
                            className="rounded-md border border-red-200 bg-white px-2.5 py-1 text-xs font-medium text-red-700 hover:bg-red-50"
                          >
                            Delete
                          </button>
                        ) : (
                          <>
                            <button
                              type="button"
                              onClick={() => void onDeleteProject(p.id)}
                              className="rounded-md bg-red-600 px-2.5 py-1 text-xs font-semibold text-white hover:bg-red-700"
                            >
                              Confirm delete
                            </button>
                            <button
                              type="button"
                              onClick={() => setPendingDeleteId(null)}
                              className={buttonClass}
                            >
                              Cancel
                            </button>
                          </>
                        )}
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      {/* Selected project workspace */}
      {selectedProject !== null && (
        <div className="flex flex-col gap-5 border-t border-slate-200 pt-5">
          <div className="grid gap-4 md:grid-cols-2">
            {/* Bundle upload (managed_bundle only) */}
            {selectedProject.sourceMode === "managed_bundle" && (
              <form
                onSubmit={(e) => void onUploadBundle(e)}
                className="flex flex-col gap-2 rounded-md border border-slate-200 bg-slate-50 p-4"
              >
                <h3 className="text-sm font-semibold text-slate-900">Upload project bundle</h3>
                <p className="text-xs text-slate-600">
                  Upload a `.tar.gz` or `.zip` archive with `dbt_project.yml` at the root. Any
                  `profiles.yml` is stripped.
                </p>
                <label className="flex flex-col gap-1">
                  <span className={labelClass}>Bundle archive</span>
                  <input
                    ref={bundleInputRef}
                    type="file"
                    accept=".tar.gz,.tgz,.zip"
                    onChange={(e) => setBundleFile(e.target.files?.[0] ?? null)}
                    className="text-xs text-slate-700"
                  />
                </label>
                <button
                  type="submit"
                  disabled={uploading || bundleFile === null}
                  className={`${buttonClass} self-start`}
                >
                  {uploading ? "Uploading…" : "Upload bundle"}
                </button>
              </form>
            )}

            {/* Direct artifact import (FR-8) */}
            <form
              onSubmit={(e) => void onImportArtifacts(e)}
              className="flex flex-col gap-2 rounded-md border border-slate-200 bg-slate-50 p-4"
            >
              <h3 className="text-sm font-semibold text-slate-900">Import dbt artifacts</h3>
              <p className="text-xs text-slate-600">
                Upload pre-built `manifest.json` (v10–v12) and optional `run_results.json` (v4–v6).
                Works without Python.
              </p>
              <label className="flex flex-col gap-1">
                <span className={labelClass}>manifest.json</span>
                <input
                  ref={manifestInputRef}
                  type="file"
                  accept=".json,application/json"
                  onChange={(e) => setManifestFile(e.target.files?.[0] ?? null)}
                  className="text-xs text-slate-700"
                />
              </label>
              <label className="flex flex-col gap-1">
                <span className={labelClass}>run_results.json (optional)</span>
                <input
                  ref={resultsInputRef}
                  type="file"
                  accept=".json,application/json"
                  onChange={(e) => setRunResultsFile(e.target.files?.[0] ?? null)}
                  className="text-xs text-slate-700"
                />
              </label>
              <button
                type="submit"
                disabled={uploading || manifestFile === null}
                className={`${buttonClass} self-start`}
              >
                {uploading ? "Importing…" : "Import artifacts"}
              </button>
            </form>
          </div>

          {/* Run dbt form (FR-5) */}
          <form
            onSubmit={(e) => void onTriggerRun(e)}
            className="flex flex-col gap-3 rounded-md border border-slate-200 p-4"
          >
            <h3 className="text-sm font-semibold text-slate-900">
              Run dbt — {selectedProject.name}
            </h3>
            <div className="flex flex-wrap items-end gap-3">
              <label className="flex w-36 flex-col gap-1">
                <span className={labelClass}>Command</span>
                <select
                  value={command}
                  onChange={(e) =>
                    setCommand(e.target.value as Exclude<DbtCommand, "artifact_import">)
                  }
                  className={fieldClass}
                >
                  {RUN_COMMANDS.map((cmd) => (
                    <option key={cmd} value={cmd}>
                      {cmd}
                    </option>
                  ))}
                </select>
              </label>
              <label className="flex w-48 flex-col gap-1">
                <span className={labelClass}>Select (optional)</span>
                <input
                  value={selectExpr}
                  onChange={(e) => setSelectExpr(e.target.value)}
                  placeholder="stg_orders+"
                  className={fieldClass}
                />
              </label>
              <label className="flex w-48 flex-col gap-1">
                <span className={labelClass}>Exclude (optional)</span>
                <input
                  value={excludeExpr}
                  onChange={(e) => setExcludeExpr(e.target.value)}
                  className={fieldClass}
                />
              </label>
              <label className="flex w-32 flex-col gap-1">
                <span className={labelClass}>Timeout (s)</span>
                <input
                  type="number"
                  min={1}
                  max={3600}
                  value={runTimeout}
                  onChange={(e) => setRunTimeout(e.target.value)}
                  placeholder={String(selectedProject.timeoutSecs)}
                  className={fieldClass}
                />
              </label>
              {(command === "run" || command === "build") && (
                <label className="flex items-center gap-1.5 pb-1.5 text-xs text-slate-700">
                  <input
                    type="checkbox"
                    checked={fullRefresh}
                    onChange={(e) => setFullRefresh(e.target.checked)}
                  />
                  Full refresh
                </label>
              )}
              <button
                type="submit"
                disabled={triggering}
                className="rounded-md bg-indigo-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-indigo-700 disabled:opacity-60"
              >
                {triggering ? "Starting…" : "Run dbt"}
              </button>
            </div>
          </form>

          {/* Runs list & log/results inspector */}
          <div className="flex flex-col gap-3 rounded-md border border-slate-200 p-4">
            <div className="flex items-center justify-between">
              <h3 className="text-sm font-semibold text-slate-900">Runs</h3>
              <button
                type="button"
                onClick={() => void refreshProjectDetails(selectedProject.id)}
                className={buttonClass}
              >
                Refresh runs
              </button>
            </div>
            {runs.length === 0 ? (
              <p className="text-xs text-slate-500">No runs or artifact imports yet.</p>
            ) : (
              <div className="overflow-x-auto">
                <table aria-label="dbt runs" className="w-full text-left text-xs">
                  <thead className="text-slate-600">
                    <tr>
                      <th className="py-1 pr-3 font-medium">#</th>
                      <th className="py-1 pr-3 font-medium">Command</th>
                      <th className="py-1 pr-3 font-medium">Status</th>
                      <th className="py-1 pr-3 font-medium">Models (ok/fail)</th>
                      <th className="py-1 pr-3 font-medium">Tests (pass/fail)</th>
                      <th className="py-1 pr-3 font-medium">Created</th>
                      <th className="py-1 font-medium">Actions</th>
                    </tr>
                  </thead>
                  <tbody>
                    {runs.map((r) => (
                      <tr key={r.id} className="border-t border-slate-100">
                        <td className="py-1.5 pr-3 font-mono text-slate-700">{r.runSeq}</td>
                        <td className="py-1.5 pr-3 font-mono text-slate-900">{r.command}</td>
                        <td className="py-1.5 pr-3">
                          <RunStatusBadge status={r.status} />
                        </td>
                        <td className="py-1.5 pr-3 text-slate-700">
                          {r.modelsSucceeded} / {r.modelsFailed}
                        </td>
                        <td className="py-1.5 pr-3 text-slate-700">
                          {r.testsPassed} / {r.testsFailed}
                        </td>
                        <td className="py-1.5 pr-3 text-slate-500">
                          {new Date(r.createdAt).toLocaleString()}
                        </td>
                        <td className="py-1.5">
                          <div className="flex gap-1.5">
                            <button
                              type="button"
                              onClick={() => void onInspectRun(r.id)}
                              className={buttonClass}
                            >
                              Inspect
                            </button>
                            {(r.status === "queued" || r.status === "running") && (
                              <button
                                type="button"
                                onClick={() => void onCancelRun(r.id)}
                                className="rounded-md border border-red-200 bg-white px-2.5 py-1 text-xs font-medium text-red-700 hover:bg-red-50"
                              >
                                Cancel
                              </button>
                            )}
                          </div>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}

            {inspectedRun !== null && (
              <div className="mt-2 flex flex-col gap-3 rounded-md border border-slate-200 bg-slate-50 p-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2 text-xs font-semibold text-slate-900">
                    <span>
                      Run #{inspectedRun.runSeq} ({inspectedRun.command})
                    </span>
                    <RunStatusBadge status={inspectedRun.status} />
                  </div>
                  <button
                    type="button"
                    onClick={() => setInspectedRun(null)}
                    className={buttonClass}
                  >
                    Close
                  </button>
                </div>
                {inspectedRun.errorSummary && (
                  <p role="alert" className="text-xs text-red-800">
                    {inspectedRun.errorSummary}
                  </p>
                )}
                <div>
                  <h4 className="mb-1 text-xs font-medium text-slate-700">Log output (redacted)</h4>
                  <pre className="max-h-56 overflow-auto rounded bg-slate-900 p-2 font-mono text-[11px] text-slate-100">
                    {inspectedRun.logTail || "(no log output)"}
                  </pre>
                </div>
                {inspectedRun.nodeResults.length > 0 && (
                  <div className="overflow-x-auto">
                    <h4 className="mb-1 text-xs font-medium text-slate-700">Node results</h4>
                    <table aria-label="Run node results" className="w-full text-left text-xs">
                      <thead className="text-slate-600">
                        <tr>
                          <th className="py-1 pr-3 font-medium">Node</th>
                          <th className="py-1 pr-3 font-medium">Type</th>
                          <th className="py-1 pr-3 font-medium">Status</th>
                          <th className="py-1 pr-3 font-medium">Time (ms)</th>
                          <th className="py-1 pr-3 font-medium">Rows / Failures</th>
                          <th className="py-1 font-medium">Message</th>
                        </tr>
                      </thead>
                      <tbody>
                        {inspectedRun.nodeResults.map((nr) => (
                          <tr key={nr.uniqueId} className="border-t border-slate-200">
                            <td className="py-1 pr-3 font-mono text-slate-900">{nr.uniqueId}</td>
                            <td className="py-1 pr-3 text-slate-600">{nr.resourceType}</td>
                            <td className="py-1 pr-3">
                              <NodeResultBadge status={nr.status} />
                            </td>
                            <td className="py-1 pr-3 text-slate-700">{nr.executionTimeMs}</td>
                            <td className="py-1 pr-3 text-slate-700">
                              {nr.rowsAffected ?? "—"} / {nr.failures ?? "—"}
                            </td>
                            <td className="py-1 break-words text-slate-600">{nr.message ?? ""}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
              </div>
            )}
          </div>

          {/* Parsed nodes & contract checks (FR-7, FR-13, FR-15(3)) */}
          <div className="flex flex-col gap-3 rounded-md border border-slate-200 p-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-sm font-semibold text-slate-900">
                Catalog nodes ({nodes.length})
              </h3>
              <div className="flex flex-wrap gap-1.5">
                {NODE_FILTERS.map((kind) => (
                  <button
                    key={kind}
                    type="button"
                    aria-pressed={nodeFilter === kind}
                    onClick={() => setNodeFilter(kind)}
                    className={`rounded-md px-2.5 py-1 text-xs font-medium ${
                      nodeFilter === kind
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    {kind}
                  </button>
                ))}
              </div>
            </div>
            {visibleNodes.length === 0 ? (
              <p className="text-xs text-slate-500">
                No nodes yet. Import a `manifest.json` or run `dbt parse`.
              </p>
            ) : (
              <div className="overflow-x-auto">
                <table aria-label="dbt catalog nodes" className="w-full text-left text-xs">
                  <thead className="text-slate-600">
                    <tr>
                      <th className="py-1 pr-3 font-medium">Name</th>
                      <th className="py-1 pr-3 font-medium">Type</th>
                      <th className="py-1 pr-3 font-medium">Relation</th>
                      <th className="py-1 pr-3 font-medium">Columns</th>
                      <th className="py-1 font-medium">Last result</th>
                    </tr>
                  </thead>
                  <tbody>
                    {visibleNodes.map((n) => (
                      <tr
                        key={n.uniqueId}
                        className={`border-t border-slate-100 ${
                          n.uniqueId === selectedNodeId ? "bg-indigo-50/50" : ""
                        }`}
                      >
                        <td className="py-1.5 pr-3">
                          <button
                            type="button"
                            onClick={() => setSelectedNodeId(n.uniqueId)}
                            className="font-mono font-semibold text-indigo-700 hover:underline"
                          >
                            {n.name}
                          </button>
                          {n.contractEnforced && (
                            <span className="ml-2 rounded bg-slate-100 px-1.5 py-0.5 text-[10px] font-semibold text-slate-700">
                              contract
                            </span>
                          )}
                        </td>
                        <td className="py-1.5 pr-3 text-slate-700">
                          {n.resourceType}
                          {n.materialization ? ` (${n.materialization})` : ""}
                        </td>
                        <td className="py-1.5 pr-3 font-mono text-slate-700">
                          {n.schemaName}.{n.relationName}
                        </td>
                        <td className="py-1.5 pr-3 text-slate-700">{n.columns.length}</td>
                        <td className="py-1.5">
                          {n.lastResult ? (
                            <NodeResultBadge status={n.lastResult.status} />
                          ) : (
                            <span className="text-slate-400">—</span>
                          )}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}

            {selectedNode !== null && (
              <div className="mt-2 flex flex-col gap-3 rounded-md border border-slate-200 bg-slate-50 p-3 text-xs">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <div className="font-mono font-semibold text-slate-900">
                      {selectedNode.uniqueId}
                    </div>
                    {selectedNode.description && (
                      <p className="mt-0.5 text-slate-600">{selectedNode.description}</p>
                    )}
                  </div>
                  {["model", "seed", "snapshot"].includes(selectedNode.resourceType) && (
                    <button
                      type="button"
                      disabled={contractBusy}
                      onClick={() => void onCheckContract(selectedNode)}
                      className={buttonClass}
                    >
                      {contractBusy ? "Checking…" : "Check contract"}
                    </button>
                  )}
                </div>

                {contractError !== null && <ErrorAlert error={contractError} />}
                {contractRuns.length > 0 && (
                  <div className="rounded border border-slate-200 bg-white p-2.5">
                    <h4 className="mb-1.5 font-medium text-slate-700">Latest contract check</h4>
                    <ContractResultView run={contractRuns[0]} />
                  </div>
                )}

                {selectedNode.columns.length > 0 && (
                  <div className="overflow-x-auto">
                    <table aria-label="Node columns" className="w-full text-left text-xs">
                      <thead className="text-slate-600">
                        <tr>
                          <th className="py-1 pr-3 font-medium">Column</th>
                          <th className="py-1 pr-3 font-medium">Type</th>
                          <th className="py-1 font-medium">Constraints</th>
                        </tr>
                      </thead>
                      <tbody>
                        {selectedNode.columns.map((c) => (
                          <tr key={c.name} className="border-t border-slate-200">
                            <td className="py-1 pr-3 font-mono text-slate-900">{c.name}</td>
                            <td className="py-1 pr-3 text-slate-700">{c.dataType ?? "—"}</td>
                            <td className="py-1 text-slate-600">
                              {[
                                c.notNull ? "not_null" : null,
                                c.unique ? "unique" : null,
                                c.acceptedValues ? `accepted_values(${c.acceptedValues.join(", ")})` : null,
                              ]
                                .filter(Boolean)
                                .join(", ") || "—"}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}

                {(selectedNode.compiledSql || selectedNode.rawSql) && (
                  <div>
                    <h4 className="mb-1 font-medium text-slate-700">
                      {selectedNode.compiledSql ? "Compiled SQL" : "Raw SQL"} (read-only)
                    </h4>
                    <pre className="max-h-48 overflow-auto rounded bg-slate-900 p-2 font-mono text-[11px] text-slate-100">
                      {selectedNode.compiledSql ?? selectedNode.rawSql}
                    </pre>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
