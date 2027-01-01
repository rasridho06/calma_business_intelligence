/**
 * Typed client for the Calma control-plane API (`/api/v1`).
 *
 * Every request is same-origin, carries the `HttpOnly` session cookie
 * (`credentials: "include"`), and enforces an `AbortSignal` timeout so a hung
 * backend can never freeze the UI (M1 review finding #3).
 */

/** Base path of the API, always relative to the origin root. */
const API_BASE = "/api/v1";

/** Default HTTP request timeout in milliseconds. */
const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;

/** Timeout for file uploads and long-running queries in milliseconds. */
const LONG_REQUEST_TIMEOUT_MS = 65_000;

/** The roles the backend can assign (`UserRole` in the spec). */
export type UserRole = "admin" | "editor" | "viewer";

/** The role of a user as it arrives from the API. */
export type UserRoleValue = UserRole | (string & {});

const KNOWN_ROLES: ReadonlySet<string> = new Set<UserRole>(["admin", "editor", "viewer"]);

/** The public representation of a user (`UserDto` in the spec). */
export interface UserDto {
  id: string;
  email: string;
  name: string;
  role: UserRoleValue;
  disabled: boolean;
  createdAt: string;
}

/** The payload of `GET /api/v1/health`. */
export interface HealthDto {
  status: string;
  db: string;
  version: string;
}

/** The body of `POST /api/v1/auth/bootstrap`. */
export interface BootstrapPayload {
  bootstrapToken: string;
  name: string;
  email: string;
  password: string;
}

/** The body of `POST /api/v1/auth/login`. */
export interface LoginPayload {
  email: string;
  password: string;
}

/** Connector engine types (`FR-6`). */
export type ConnectorType = "postgres" | "clickhouse" | "local_file";

/** A discovered column (`FR-7`). */
export interface DiscoveredColumnDto {
  name: string;
  dataType: string;
  nullable: boolean;
  isPrimaryKey: boolean;
}

/** A discovered table or Parquet dataset (`FR-7`, `FR-8`). */
export interface DiscoveredTableDto {
  id: string;
  schemaName: string;
  name: string;
  tableType: "table" | "view" | "materialized_view" | "parquet" | string;
  isQueryable: boolean;
  rowCount: number | null;
  columns: DiscoveredColumnDto[];
}

/** Public connector representation (`ConnectorDto` in the spec). */
export interface ConnectorDto {
  id: string;
  name: string;
  type: ConnectorType | string;
  host: string | null;
  port: number | null;
  database: string | null;
  schema: string | null;
  username: string | null;
  hasPassword: boolean;
  tls: boolean;
  status: "connected" | "disconnected" | "error" | string;
  lastError: string | null;
  lastTestedAt: string | null;
  tables: DiscoveredTableDto[];
}

/** Body of `POST /api/v1/connectors`. */
export interface CreateConnectorPayload {
  name: string;
  type: ConnectorType;
  host?: string | undefined;
  port?: number | undefined;
  database?: string | undefined;
  schema?: string | undefined;
  username?: string | undefined;
  password?: string | undefined;
  tls?: boolean | undefined;
}

/** Response of `POST /api/v1/connectors/:id/test` (`AC-5`). */
export interface TestConnectorResponse {
  success: boolean;
  status: string;
  error: string | null;
  tables: DiscoveredTableDto[];
}

/** Body of `POST /api/v1/query/execute` (`FR-9`, `NFR-4`). */
export interface QueryExecuteRequest {
  connectorId: string;
  sql: string;
  timeoutMs?: number | undefined;
  maxRows?: number | undefined;
  maxBytes?: number | undefined;
}

/** Column header in `QueryExecuteResponse`. */
export interface QueryColumnDto {
  name: string;
  arrowType: string;
}

/** Response of `POST /api/v1/query/execute` (`AC-7`). */
export interface QueryExecuteResponse {
  columns: QueryColumnDto[];
  rows: unknown[][];
  rowCount: number;
  truncated: boolean;
  elapsedMs: number;
}

/** Status of a query history entry (`Spec 04 FR-13`). */
export type QueryHistoryStatus = "success" | "failed" | "rejected" | "abandoned";

/** One entry returned by `GET /api/v1/query/history`. */
export interface QueryHistoryEntryDto {
  id: string;
  userId: string;
  connectorId: string | null;
  sql: string;
  status: QueryHistoryStatus;
  errorCode: string | null;
  elapsedMs: number;
  rowCount: number | null;
  truncated: boolean;
  startedAt: string;
}

/** Paginated response of `GET /api/v1/query/history`. */
export interface QueryHistoryPageDto {
  items: QueryHistoryEntryDto[];
  nextCursor: string | null;
}

/** One saved query (`Spec 04 FR-17`). */
export interface SavedQueryDto {
  id: string;
  name: string;
  description: string;
  connectorId: string | null;
  sql: string;
  ownerId: string;
  version: number;
  createdAt: string;
  updatedAt: string;
}

/** Payload for `POST /api/v1/saved-queries`. */
export interface CreateSavedQueryRequest {
  name: string;
  description: string;
  connectorId: string | null;
  sql: string;
}

/** Payload for `PUT /api/v1/saved-queries/:id`. */
export interface UpdateSavedQueryRequest extends CreateSavedQueryRequest {
  version: number;
}

/** Sync execution mode (`FR-12`). */
export type SyncMode = "full_snapshot" | "incremental";

/** Cursor column kind (`FR-12`). */
export type CursorType = "timestamp" | "int64" | "text";

/** Schema drift policy (`FR-13`, `AC-9`). */
export type SchemaPolicy = "auto_add_nullable" | "pause_and_warn";

/** Sync run lifecycle status (`FR-12`, `FR-19`, `AC-9`). */
export type SyncRunStatus =
  | "queued"
  | "running"
  | "success"
  | "failed"
  | "paused_schema_drift";

/** A user as an owner or in the history (`Spec 01B`). */
export interface UserRefDto {
  id: string;
  name: string;
  disabled: boolean;
}

/** Public representation of a sync pipeline (`SyncPipelineDto` in `sync_pipelines.rs`). */
export interface SyncPipelineDto {
  id: string;
  name: string;
  sourceConnectorId: string;
  sourceSchema: string;
  sourceTable: string;
  targetConnectorId: string;
  targetDatabase: string;
  targetTable: string;
  primaryKey: string[];
  mode: SyncMode;
  cursorColumn: string | null;
  cursorType: CursorType | null;
  lastCursorValue: string | null;
  schemaPolicy: SchemaPolicy;
  batchSize: number;
  cursorLookbackSeconds: number;
  cursorSafetyLagSeconds: number;
  excludeColumns: string[];
  description: string;
  owner: UserRefDto;
  deletesPropagated: boolean;
  createdBy: string;
  createdAt: string;
  updatedAt: string;
}

/** Column type mapping preview included in `GET /api/v1/sync-pipelines/:id`. */
export interface SyncPipelineColumnPreviewDto {
  name: string;
  pgType: string;
  clickhouseType: string;
  nullable: boolean;
  isUnconstrainedNumeric: boolean;
}

/** Detail response of `GET /api/v1/sync-pipelines/:id`. */
export interface SyncPipelineDetailDto extends SyncPipelineDto {
  columns: SyncPipelineColumnPreviewDto[];
  warnings: string[];
}

/** Body of `POST /api/v1/sync-pipelines`. */
export interface CreateSyncPipelinePayload {
  name: string;
  sourceConnectorId: string;
  sourceSchema: string;
  sourceTable: string;
  targetConnectorId: string;
  targetDatabase: string;
  targetTable: string;
  primaryKey: string[];
  mode: SyncMode;
  cursorColumn?: string | null | undefined;
  cursorType?: CursorType | null | undefined;
  schemaPolicy: SchemaPolicy;
  batchSize?: number | undefined;
  cursorLookbackSeconds?: number | undefined;
  cursorSafetyLagSeconds?: number | undefined;
  excludeColumns?: string[] | undefined;
  description?: string | undefined;
  ownerId?: string | undefined;
}

/** Public representation of a sync run (`SyncRunDto` in `sync_pipelines.rs`). */
export interface SyncRunDto {
  id: string;
  pipelineId: string;
  status: SyncRunStatus;
  rowsRead: number;
  rowsWritten: number;
  bytesWritten: number;
  rowsSkippedNullCursor: number;
  runSeq: number;
  cursorBefore: string | null;
  cursorAfter: string | null;
  errorSummary: string | null;
  startedAt: string | null;
  finishedAt: string | null;
  createdAt: string;
}

/**
 * A failed API call.
 *
 * `code` is the backend error code of the envelope (`UNAUTHORIZED`,
 * `QUERY_NOT_READ_ONLY`, `QUERY_TIMEOUT`, `BYTE_LIMIT_EXCEEDED`, ...).
 */
export class ApiError extends Error {
  readonly code: string;
  readonly status: number;
  readonly details: unknown;

  constructor(code: string, message: string, status: number, details?: unknown) {
    super(message);
    this.name = "ApiError";
    this.code = code;
    this.status = status;
    this.details = details;
  }
}

interface ErrorEnvelope {
  error?: {
    code?: unknown;
    message?: unknown;
    details?: unknown;
  };
}

function isErrorEnvelope(body: unknown): body is ErrorEnvelope {
  return typeof body === "object" && body !== null && "error" in body;
}

/**
 * Perform an API request with an enforced `AbortSignal` timeout.
 */
export async function request<T>(
  path: string,
  init?: RequestInit,
  timeoutMs: number = DEFAULT_REQUEST_TIMEOUT_MS,
): Promise<T> {
  const headers = new Headers(init?.headers);
  headers.set("Accept", "application/json");
  const isFormData = typeof FormData !== "undefined" && init?.body instanceof FormData;
  if (init?.body !== undefined && !isFormData && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  const controller = new AbortController();
  const externalSignal = init?.signal;
  const onExternalAbort = (): void => controller.abort();
  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort();
    } else {
      externalSignal.addEventListener("abort", onExternalAbort, { once: true });
    }
  }

  const timer = window.setTimeout(() => controller.abort(), timeoutMs);

  try {
    let response: Response;
    try {
      response = await fetch(`${API_BASE}${path}`, {
        ...init,
        headers,
        credentials: "include",
        signal: controller.signal,
      });
    } catch (cause) {
      if (cause instanceof DOMException && cause.name === "AbortError") {
        throw new ApiError("REQUEST_TIMEOUT", "the request timed out", 408);
      }
      throw cause;
    } finally {
      window.clearTimeout(timer);
    }

    if (!response.ok) {
      throw await toApiError(response);
    }

    if (response.status === 204) {
      return undefined as T;
    }

    const text = await response.text();
    if (text.length === 0) {
      return undefined as T;
    }
    return JSON.parse(text) as T;
  } finally {
    // Kept until the body has arrived, so Cancel stops a large download too.
    externalSignal?.removeEventListener("abort", onExternalAbort);
  }
}

async function toApiError(response: Response): Promise<ApiError> {
  let code = `HTTP_${response.status}`;
  let message = `the request failed with status ${response.status}`;
  let details: unknown;

  try {
    const body: unknown = await response.json();
    if (isErrorEnvelope(body) && body.error) {
      if (typeof body.error.code === "string") {
        code = body.error.code;
      }
      if (typeof body.error.message === "string") {
        message = body.error.message;
      }
      details = body.error.details;
    }
  } catch {
    // Non-JSON body keeps defaults.
  }

  return new ApiError(code, message, response.status, details);
}

function toUserDto(raw: unknown): UserDto {
  const source = (
    typeof raw === "object" && raw !== null ? raw : {}
  ) as Record<string, unknown>;
  const rawRole = typeof source.role === "string" ? source.role.trim() : "";
  const normalized = rawRole.toLowerCase();
  return {
    id: typeof source.id === "string" ? source.id : "",
    email: typeof source.email === "string" ? source.email : "",
    name: typeof source.name === "string" ? source.name : "",
    role: KNOWN_ROLES.has(normalized)
      ? (normalized as UserRole)
      : rawRole.length > 0
        ? rawRole
        : "unknown",
    disabled: source.disabled === true,
    createdAt: typeof source.createdAt === "string" ? source.createdAt : "",
  };
}

/** `GET /api/v1/health` → `{ status, db, version }`. */
export function health(): Promise<HealthDto> {
  return request<HealthDto>("/health", { method: "GET" }, 10_000);
}

/** `GET /api/v1/auth/me` → the current `UserDto`; rejects with `401`. */
export function me(): Promise<UserDto> {
  return request<unknown>("/auth/me", { method: "GET" }).then(toUserDto);
}

/** `POST /api/v1/auth/bootstrap` — creates the first administrator. */
export function bootstrap(payload: BootstrapPayload): Promise<UserDto> {
  return request<unknown>("/auth/bootstrap", {
    method: "POST",
    body: JSON.stringify({
      bootstrapToken: payload.bootstrapToken,
      name: payload.name,
      email: payload.email,
      password: payload.password,
    }),
  }).then(toUserDto);
}

/** `POST /api/v1/auth/login` — sets the session cookie. */
export function login(payload: LoginPayload): Promise<UserDto> {
  return request<unknown>("/auth/login", {
    method: "POST",
    body: JSON.stringify({
      email: payload.email,
      password: payload.password,
    }),
  }).then(toUserDto);
}

/** `POST /api/v1/auth/logout` — revokes the session and clears the cookie. */
export function logout(): Promise<void> {
  return request<void>("/auth/logout", { method: "POST" });
}

/** `GET /api/v1/users` → users (administrators only). */
export function listUsers(): Promise<UserDto[]> {
  return request<unknown[]>("/users", { method: "GET" }).then((rows) =>
    Array.isArray(rows) ? rows.map(toUserDto) : [],
  );
}

/** `GET /api/v1/connectors` → connectors with their discovered tables. */
export function listConnectors(): Promise<ConnectorDto[]> {
  return request<ConnectorDto[]>("/connectors", { method: "GET" });
}

/** `POST /api/v1/connectors` → create a PostgreSQL or ClickHouse connector. */
export function createConnector(payload: CreateConnectorPayload): Promise<ConnectorDto> {
  return request<ConnectorDto>("/connectors", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

/** `DELETE /api/v1/connectors/:id` → remove a connector. */
export function deleteConnector(id: string): Promise<void> {
  return request<void>(`/connectors/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

/** `POST /api/v1/connectors/:id/test` → run real connection & schema discovery. */
export function testConnector(id: string): Promise<TestConnectorResponse> {
  return request<TestConnectorResponse>(
    `/connectors/${encodeURIComponent(id)}/test`,
    { method: "POST", body: JSON.stringify({}) },
    35_000,
  );
}

/** `POST /api/v1/connectors/upload` → upload a CSV/Parquet file as a `local_file` table. */
export function uploadConnectorFile(formData: FormData): Promise<ConnectorDto> {
  return request<ConnectorDto>(
    "/connectors/upload",
    { method: "POST", body: formData },
    LONG_REQUEST_TIMEOUT_MS,
  );
}

/** `PATCH /api/v1/connectors/:id/tables/:tableId` → toggle `isQueryable` (admin only). */
export function toggleTableQueryable(
  connectorId: string,
  tableId: string,
  isQueryable: boolean,
): Promise<{ id: string; isQueryable: boolean }> {
  return request<{ id: string; isQueryable: boolean }>(
    `/connectors/${encodeURIComponent(connectorId)}/tables/${encodeURIComponent(tableId)}`,
    {
      method: "PATCH",
      body: JSON.stringify({ isQueryable }),
    },
  );
}

/** `POST /api/v1/query/execute` → execute a guarded read-only SQL query. */
export function executeQuery(
  payload: QueryExecuteRequest,
  signal?: AbortSignal,
): Promise<QueryExecuteResponse> {
  const timeoutMs = Math.min(
    (payload.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS) + 5_000,
    LONG_REQUEST_TIMEOUT_MS,
  );
  return request<QueryExecuteResponse>(
    "/query/execute",
    {
      method: "POST",
      body: JSON.stringify(payload),
      ...(signal ? { signal } : {}),
    },
    timeoutMs,
  );
}

/** `GET /api/v1/query/history` → newest-first query history for this user (or all for admin). */
export function listQueryHistory(filter: {
  connectorId?: string;
  status?: string;
  cursor?: string;
  limit?: number;
}): Promise<QueryHistoryPageDto> {
  const params = new URLSearchParams();
  if (filter.connectorId) params.set("connectorId", filter.connectorId);
  if (filter.status) params.set("status", filter.status);
  if (filter.cursor) params.set("cursor", filter.cursor);
  params.set("limit", String(filter.limit ?? 50));
  return request<QueryHistoryPageDto>(`/query/history?${params.toString()}`, { method: "GET" });
}

/** `GET /api/v1/saved-queries` → all saved queries visible to writers. */
export function listSavedQueries(): Promise<SavedQueryDto[]> {
  return request<SavedQueryDto[]>("/saved-queries", { method: "GET" });
}

/** `POST /api/v1/saved-queries` → save a named query. */
export function createSavedQuery(payload: CreateSavedQueryRequest): Promise<SavedQueryDto> {
  return request<SavedQueryDto>("/saved-queries", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

/** `PUT /api/v1/saved-queries/:id` → update a saved query with optimistic lock `version`. */
export function updateSavedQuery(
  id: string,
  payload: UpdateSavedQueryRequest,
): Promise<SavedQueryDto> {
  return request<SavedQueryDto>(`/saved-queries/${encodeURIComponent(id)}`, {
    method: "PUT",
    body: JSON.stringify(payload),
  });
}

/** `DELETE /api/v1/saved-queries/:id` → delete a saved query (`owner` or `admin`). */
export function deleteSavedQuery(id: string): Promise<void> {
  return request<void>(`/saved-queries/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

/** `GET /api/v1/sync-pipelines` → all configured sync pipelines (`admin` / `editor`). */
export function listSyncPipelines(): Promise<SyncPipelineDto[]> {
  return request<SyncPipelineDto[]>("/sync-pipelines", { method: "GET" });
}

/** `POST /api/v1/sync-pipelines` → create a PostgreSQL → ClickHouse sync pipeline. */
export function createSyncPipeline(
  payload: CreateSyncPipelinePayload,
): Promise<SyncPipelineDto> {
  return request<SyncPipelineDto>("/sync-pipelines", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

/** `GET /api/v1/sync-pipelines/:id` → pipeline details, column preview, and warnings. */
export function getSyncPipeline(id: string): Promise<SyncPipelineDetailDto> {
  return request<SyncPipelineDetailDto>(
    `/sync-pipelines/${encodeURIComponent(id)}`,
    { method: "GET" },
  );
}

/** `DELETE /api/v1/sync-pipelines/:id` → delete a sync pipeline with no active run. */
export function deleteSyncPipeline(id: string): Promise<void> {
  return request<void>(`/sync-pipelines/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

/** `POST /api/v1/sync-pipelines/:id/run` → enqueue a sync run (optionally wait). */
export function triggerSyncRun(id: string, wait?: boolean): Promise<SyncRunDto> {
  const qs = wait ? "?wait=true" : "";
  return request<SyncRunDto>(
    `/sync-pipelines/${encodeURIComponent(id)}/run${qs}`,
    { method: "POST" },
    wait ? LONG_REQUEST_TIMEOUT_MS : DEFAULT_REQUEST_TIMEOUT_MS,
  );
}

/** `GET /api/v1/sync-pipelines/:id/runs` → run history for a sync pipeline. */
export function listSyncRuns(id: string, limit?: number): Promise<SyncRunDto[]> {
  const qs =
    limit !== undefined ? `?limit=${encodeURIComponent(String(limit))}` : "";
  return request<SyncRunDto[]>(
    `/sync-pipelines/${encodeURIComponent(id)}/runs${qs}`,
    { method: "GET" },
  );
}

// ---------------------------------------------------------------------------
// Spec 01B: change and run history
// ---------------------------------------------------------------------------

export type ActivityTargetType = "sync_pipeline" | "dbt_project" | "schedule" | "connector";

/** The object whose activity is shown. */
export interface ActivityTarget {
  id: string;
  name: string;
  kind: "process" | "schedule";
  /** Only the runs that were created while this fire was open. */
  during?: ScheduleFireDto;
}

export interface ActivityPageDto<T> {
  items: T[];
  nextCursor: string | null;
}

export interface ActivityChangeDto {
  id: string;
  at: string;
  user: UserRefDto | null;
  action: string;
  target: { type: ActivityTargetType; id: string; name: string; deleted: boolean };
  /** Empty for events that were recorded before Spec 01B. */
  changes: { field: string; before: unknown; after: unknown }[];
  definition: Record<string, unknown> | null;
  passwordChanged: boolean;
}

interface ConnectorSnapshotDto {
  connectorId: string;
  connectorName: string;
  connectorType: string;
}

export interface RunDefinitionDto {
  source: ConnectorSnapshotDto | null;
  target: ConnectorSnapshotDto;
  settings: Record<string, unknown>;
}

export interface ActivityRunDto {
  id: string;
  kind: "sync" | "dbt";
  process: { id: string; name: string; deleted: boolean };
  runSeq: number;
  status: SyncRunStatus | "cancelled";
  startedBy: UserRefDto;
  createdAt: string;
  startedAt: string | null;
  finishedAt: string | null;
  error: string | null;
  /** `null` for runs from before Spec 01B. */
  definition: RunDefinitionDto | null;
  sync: {
    rowsRead: number;
    rowsWritten: number;
    bytesWritten: number;
    cursorBefore: string | null;
    cursorAfter: string | null;
    addedColumns: { name: string; type: string }[];
  } | null;
  dbt: {
    command: string;
    modelsSucceeded: number;
    modelsFailed: number;
    testsPassed: number;
    testsFailed: number;
  } | null;
  /** The schedule that started the run. */
  schedule: { id: string; name: string; deleted: boolean; fireId: string; attempt: number } | null;
}

/** `GET /api/v1/owners` → the users who may own a process. */
export function listOwners(): Promise<UserRefDto[]> {
  return request<UserRefDto[]>("/owners", { method: "GET" });
}

/** `GET /api/v1/activity/runs` → runs, newest first. An empty filter matches all. */
export function listRuns(filter: {
  processId: string;
  status: string;
  from: string;
  to: string;
  cursor: string;
}): Promise<ActivityPageDto<ActivityRunDto>> {
  return request<ActivityPageDto<ActivityRunDto>>(
    `/activity/runs?${new URLSearchParams(filter).toString()}`,
    { method: "GET" },
  );
}

/** `GET /api/v1/activity/changes` → changes, newest first. An empty filter matches all. */
export function listChanges(filter: {
  targetId: string;
  targetType: string;
  cursor: string;
}): Promise<ActivityPageDto<ActivityChangeDto>> {
  return request<ActivityPageDto<ActivityChangeDto>>(
    `/activity/changes?${new URLSearchParams(filter).toString()}`,
    { method: "GET" },
  );
}

// ---------------------------------------------------------------------------
// Spec 03: schedules
// ---------------------------------------------------------------------------

export interface ScheduleInput {
  name: string;
  description: string;
  /** Five fields: minute, hour, day, month, weekday. */
  cron: string;
  timezone: string;
  syncPipelineIds: string[];
  dbt: {
    projectId: string;
    command: "run" | "test" | "build";
    select: string | null;
    exclude: string | null;
  } | null;
  ownerId: string;
  alertsEnabled: boolean;
  /** 1–1440. */
  lateAfterMinutes: number | null;
}

/** One time a schedule was due or was started by hand. */
export interface ScheduleFireDto {
  id: string;
  schedule: { id: string; name: string; deleted: boolean };
  scheduledFor: string;
  trigger: "cron" | "manual";
  startedBy: UserRefDto;
  status: "open" | "success" | "failed" | "cancelled" | "missed" | "skipped_overlap";
  errorCode: "RUN_FAILED" | "TARGET_BUSY" | null;
  runs: {
    kind: "sync" | "dbt";
    runId: string;
    targetId: string;
    targetName: string;
    attempt: number;
    status: ActivityRunDto["status"];
    errorSummary: string | null;
  }[];
  createdAt: string;
  finishedAt: string | null;
}

export interface ScheduleDto extends Omit<ScheduleInput, "ownerId"> {
  id: string;
  paused: boolean;
  owner: UserRefDto;
  nextFireAt: string | null;
  lastFire: ScheduleFireDto | null;
  createdAt: string;
  updatedAt: string;
}

/** The part of a `dbt` project that the SPA uses. */
export interface DbtProjectRefDto {
  id: string;
  name: string;
}

/** `GET /api/v1/dbt-projects` */
export async function listDbtProjects(): Promise<DbtProjectRefDto[]> {
  const body = await request<{ projects: DbtProjectRefDto[] }>("/dbt-projects", { method: "GET" });
  return body.projects;
}

/** `GET /api/v1/schedules` */
export function listSchedules(): Promise<ScheduleDto[]> {
  return request<ScheduleDto[]>("/schedules", { method: "GET" });
}

/** `POST /api/v1/schedules` */
export function createSchedule(input: ScheduleInput): Promise<ScheduleDto> {
  return request<ScheduleDto>("/schedules", { method: "POST", body: JSON.stringify(input) });
}

/** `PATCH /api/v1/schedules/:id`, also for pause and resume. */
export function updateSchedule(
  id: string,
  input: Partial<ScheduleInput> & { paused?: boolean },
): Promise<ScheduleDto> {
  return request<ScheduleDto>(`/schedules/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify(input),
  });
}

/** `DELETE /api/v1/schedules/:id` */
export function deleteSchedule(id: string): Promise<void> {
  return request<void>(`/schedules/${encodeURIComponent(id)}`, { method: "DELETE" });
}

/** `POST /api/v1/schedules/:id/run` → start now, also when paused. */
export function runSchedule(id: string): Promise<ScheduleFireDto> {
  return request<ScheduleFireDto>(`/schedules/${encodeURIComponent(id)}/run`, { method: "POST" });
}

/** `POST /api/v1/schedules/preview` → the next five times in UTC. */
export function previewSchedule(
  cron: string,
  timezone: string,
): Promise<{ occurrences: string[] }> {
  return request<{ occurrences: string[] }>("/schedules/preview", {
    method: "POST",
    body: JSON.stringify({ cron, timezone }),
  });
}

/** `GET /api/v1/activity/fires` → newest first. An empty filter matches all. */
export function listFires(filter: {
  scheduleId: string;
  status: string;
  cursor: string;
}): Promise<ActivityPageDto<ScheduleFireDto>> {
  return request<ActivityPageDto<ScheduleFireDto>>(
    `/activity/fires?${new URLSearchParams(filter).toString()}`,
    { method: "GET" },
  );
}

// ---------------------------------------------------------------------------
// Milestone M4: BI Authoring & Immutable VCS DTOs / Client Functions
// ---------------------------------------------------------------------------

export type AssetKind = "dataset" | "metric" | "chart" | "dashboard";
export type ChangeAction = "create" | "update" | "delete";
export type TimeGrain = "hour" | "day" | "week" | "month" | "quarter" | "year";
export type ChartType = "bar" | "line" | "area" | "pie" | "scatter" | "table" | "kpi";
export type FilterOperator = "eq" | "in" | "gte" | "lte" | "between";
export type SortDirection = "asc" | "desc";
export type DiffChangeKind = "added" | "removed" | "modified";

export interface SortSpec {
  column: string;
  direction: SortDirection;
}

export interface DatasetDef {
  name: string;
  description?: string | undefined;
  connectorId: string;
  sql: string;
}

export interface MetricDef {
  name: string;
  description?: string | undefined;
  datasetId: string;
  expression: string;
  defaultTimeGrain?: TimeGrain | undefined;
  filterSql?: string | undefined;
}

export interface ChartDef {
  name: string;
  description?: string | undefined;
  datasetId: string;
  chartType: ChartType;
  metricIds: string[];
  dimensionColumns: string[];
  timeColumn?: string | undefined;
  timeGrain?: TimeGrain | undefined;
  limit?: number | undefined;
  sort?: SortSpec[] | undefined;
  echartsOptions?: Record<string, unknown> | undefined;
}

export interface DashboardLayoutItem {
  chartId: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface DashboardFilterDef {
  id: string;
  column: string;
  operator: FilterOperator;
  defaultValue?: unknown;
}

export interface DashboardDef {
  title: string;
  description?: string | undefined;
  layout: DashboardLayoutItem[];
  filters: DashboardFilterDef[];
}

export type AssetDefinition = DatasetDef | MetricDef | ChartDef | DashboardDef;

export interface WorkspaceAssetDto<T = unknown> {
  id: string;
  name: string;
  definition: T;
  blobHash: string;
  updatedAt: string;
  headCommitId?: string | undefined;
  publishedCommitId?: string | null | undefined;
  warnings?: string[] | undefined;
}

export interface WorkspaceResponse {
  mode: "head" | "published";
  headCommitId?: string | undefined;
  datasets: WorkspaceAssetDto<DatasetDef>[];
  metrics: WorkspaceAssetDto<MetricDef>[];
  charts: WorkspaceAssetDto<ChartDef>[];
  dashboards: WorkspaceAssetDto<DashboardDef>[];
}

export interface DashboardDto {
  id: string;
  name: string;
  publishedCommitId: string | null;
  headCommitId?: string | undefined;
  updatedAt: string;
  blobHash: string;
  definition: DashboardDef;
}

export interface DatasetPreviewRequest {
  timeoutMs?: number | undefined;
  maxRows?: number | undefined;
  maxBytes?: number | undefined;
}

export interface DatasetPreviewResponse extends QueryExecuteResponse {
  warnings: string[];
}

export interface RuntimeFilterInput {
  filterId: string;
  value: unknown;
}

export interface ChartDataRequest {
  filters?: RuntimeFilterInput[] | undefined;
  timeoutMs?: number | undefined;
  maxRows?: number | undefined;
  maxBytes?: number | undefined;
}

export interface AssetMutation {
  assetType: AssetKind;
  assetId: string;
  action: ChangeAction;
  baseBlobHash: string | null;
  payload: unknown | null;
}

export interface CreateCommitRequest {
  parentCommitId: string | null;
  message: string;
  mutations: AssetMutation[];
}

export interface AssetChangeSummaryDto {
  assetType: AssetKind;
  assetId: string;
  action: ChangeAction;
}

export interface CommitDto {
  id: string;
  branch: string;
  parentCommitId: string | null;
  authorId: string;
  authorEmail: string;
  message: string;
  contentHash: string;
  changedAssets: AssetChangeSummaryDto[];
  createdAt: string;
}

export interface FieldDiff {
  path: string;
  before: unknown;
  after: unknown;
}

export interface AssetDiffEntry {
  assetType: AssetKind;
  assetId: string;
  changeKind: DiffChangeKind;
  fieldDiffs: FieldDiff[];
}

export interface StructuralDiffResponse {
  fromCommitId: string;
  toCommitId: string;
  entries: AssetDiffEntry[];
}

export interface BlameField {
  path: string;
  commitId: string;
  authorEmail: string;
  message: string;
  updatedAt: string;
}

export interface BlameResponse {
  assetType: AssetKind;
  assetId: string;
  fields: BlameField[];
}

export interface AssetTarget {
  assetType: AssetKind;
  assetId: string;
}

export interface RollbackRequest {
  message?: string | undefined;
  assetTargets?: AssetTarget[] | undefined;
}

/** `GET /api/v1/workspace?mode=head|published`. */
export function getWorkspace(mode?: "head" | "published"): Promise<WorkspaceResponse> {
  const qs = mode ? `?mode=${encodeURIComponent(mode)}` : "";
  return request<WorkspaceResponse>(`/workspace${qs}`, { method: "GET" });
}

/** `GET /api/v1/dashboards`. */
export function listDashboards(): Promise<DashboardDto[]> {
  return request<DashboardDto[]>("/dashboards", { method: "GET" });
}

/** `POST /api/v1/dashboards/:id/publish`. */
export function publishDashboard(id: string): Promise<DashboardDto> {
  return request<DashboardDto>(`/dashboards/${encodeURIComponent(id)}/publish`, {
    method: "POST",
    body: JSON.stringify({}),
  });
}

/** `DELETE /api/v1/dashboards/:id/publish`. */
export function unpublishDashboard(id: string): Promise<void> {
  return request<void>(`/dashboards/${encodeURIComponent(id)}/publish`, {
    method: "DELETE",
  });
}

/** `POST /api/v1/datasets/:id/preview` (always sends a JSON body for `ValidJson`). */
export function previewDataset(
  id: string,
  payload: DatasetPreviewRequest = {},
): Promise<DatasetPreviewResponse> {
  const timeoutMs = Math.min(
    (payload.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS) + 5_000,
    LONG_REQUEST_TIMEOUT_MS,
  );
  return request<DatasetPreviewResponse>(
    `/datasets/${encodeURIComponent(id)}/preview`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    },
    timeoutMs,
  );
}

/** `POST /api/v1/charts/:id/data` (always sends a JSON body for `ValidJson`). */
export function getHeadChartData(
  id: string,
  payload: ChartDataRequest = {},
): Promise<QueryExecuteResponse> {
  const timeoutMs = Math.min(
    (payload.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS) + 5_000,
    LONG_REQUEST_TIMEOUT_MS,
  );
  return request<QueryExecuteResponse>(
    `/charts/${encodeURIComponent(id)}/data`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    },
    timeoutMs,
  );
}

/** `POST /api/v1/dashboards/:id/charts/:chartId/data` (always sends a JSON body for `ValidJson`). */
export function getPublishedChartData(
  dashboardId: string,
  chartId: string,
  payload: ChartDataRequest = {},
): Promise<QueryExecuteResponse> {
  const timeoutMs = Math.min(
    (payload.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS) + 5_000,
    LONG_REQUEST_TIMEOUT_MS,
  );
  return request<QueryExecuteResponse>(
    `/dashboards/${encodeURIComponent(dashboardId)}/charts/${encodeURIComponent(chartId)}/data`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    },
    timeoutMs,
  );
}

/** `GET /api/v1/commits?limit=&cursor=`. */
export function listCommits(limit = 50, cursor?: string): Promise<CommitDto[]> {
  const params = new URLSearchParams();
  params.set("limit", String(limit));
  if (cursor) {
    params.set("cursor", cursor);
  }
  return request<CommitDto[]>(`/commits?${params.toString()}`, { method: "GET" });
}

/** `POST /api/v1/commits`. */
export function createCommit(payload: CreateCommitRequest): Promise<CommitDto> {
  return request<CommitDto>("/commits", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

/** `GET /api/v1/commits/diff?from=&to=`. */
export function diffCommits(from: string, to: string): Promise<StructuralDiffResponse> {
  const params = new URLSearchParams({ from, to });
  return request<StructuralDiffResponse>(`/commits/diff?${params.toString()}`, {
    method: "GET",
  });
}

/** `GET /api/v1/blame?assetType=&assetId=`. */
export function blameAsset(assetType: AssetKind, assetId: string): Promise<BlameResponse> {
  const params = new URLSearchParams({ assetType, assetId });
  return request<BlameResponse>(`/blame?${params.toString()}`, { method: "GET" });
}

/** `POST /api/v1/commits/:id/rollback` (always sends a JSON body for `ValidJson`). */
export function rollbackCommit(
  commitId: string,
  payload: RollbackRequest = {},
): Promise<CommitDto> {
  return request<CommitDto>(`/commits/${encodeURIComponent(commitId)}/rollback`, {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

// ---------------------------------------------------------------------------
// Spec 03: alerts (administrators only)
// ---------------------------------------------------------------------------

/** The server never returns `url` and `signingSecret`. */
export interface AlertDestinationInput {
  name: string;
  type: "webhook" | "slack";
  url?: string | undefined;
  signingSecret?: string | undefined;
  enabled?: boolean;
}

export interface AlertDestinationDto {
  id: string;
  name: string;
  type: "webhook" | "slack";
  urlHost: string;
  enabled: boolean;
}

export interface AlertDeliveryDto {
  id: string;
  destinationId: string;
  fireId: string;
  scheduleName: string;
  event: "failed" | "still_failing" | "recovered" | "late";
  status: "pending" | "sent" | "failed";
  attempts: number;
  lastError: string | null;
  createdAt: string;
}

/** `GET /api/v1/alert-destinations` */
export function listAlertDestinations(): Promise<AlertDestinationDto[]> {
  return request<AlertDestinationDto[]>("/alert-destinations", { method: "GET" });
}

/** `POST /api/v1/alert-destinations` */
export function createAlertDestination(input: AlertDestinationInput): Promise<AlertDestinationDto> {
  return request<AlertDestinationDto>("/alert-destinations", {
    method: "POST",
    body: JSON.stringify(input),
  });
}

/** `PATCH /api/v1/alert-destinations/:id` */
export function updateAlertDestination(
  id: string,
  input: Partial<AlertDestinationInput>,
): Promise<AlertDestinationDto> {
  return request<AlertDestinationDto>(`/alert-destinations/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify(input),
  });
}

/** `DELETE /api/v1/alert-destinations/:id`, with its deliveries. */
export function deleteAlertDestination(id: string): Promise<void> {
  return request<void>(`/alert-destinations/${encodeURIComponent(id)}`, { method: "DELETE" });
}

/** `POST /api/v1/alert-destinations/:id/test` → one attempt, at once. */
export function testAlertDestination(
  id: string,
): Promise<{ delivered: boolean; error: string | null }> {
  return request<{ delivered: boolean; error: string | null }>(
    `/alert-destinations/${encodeURIComponent(id)}/test`,
    { method: "POST" },
  );
}

/** `GET /api/v1/alert-deliveries` → the newest 50. */
export function listAlertDeliveries(): Promise<AlertDeliveryDto[]> {
  return request<AlertDeliveryDto[]>("/alert-deliveries", { method: "GET" });
}

export interface LineageNodeDto {
  id: string;
  kind:
    | "source_table"
    | "sync_pipeline"
    | "warehouse_table"
    | "dbt_source"
    | "dbt_model"
    | "dbt_test"
    | "dataset"
    | "metric"
    | "chart"
    | "dashboard";
  name: string;
  qualifiedName: string;
  connectorId: string | null;
  dbtProjectId: string | null;
  /** `false` for a table or dbt model that the catalog does not contain. */
  materializedInWarehouse: boolean;
  isPublished: boolean;
  contractStatus: "passed" | "violated" | "unchecked" | "none";
  columnLineageStatus: "not_applicable";
  schedules: { id: string; name: string; paused: boolean }[];
}

export interface LineageEdgeDto {
  id: string;
  sourceNodeId: string;
  targetNodeId: string;
  edgeKind: string;
  confidence: string;
}

export interface LineageGraphDto {
  nodes: LineageNodeDto[];
  edges: LineageEdgeDto[];
}

export type LineageDirection = "upstream" | "downstream" | "both";

export interface ImpactAnalysisDto {
  originNodeId: string;
  direction: "upstream" | "downstream";
  summary: {
    criticalPublishedDashboards: number;
    highImpactAssets: number;
    infoAssets: number;
  };
  impacted: {
    nodeId: string;
    kind: LineageNodeDto["kind"];
    name: string;
    distance: number;
    severity: "critical" | "high" | "info";
    pinnedCommitId: string | null;
    reason: string;
  }[];
  /** `true` if more objects lie beyond the depth limit. */
  truncated: boolean;
}

/** The deepest search that the server allows. */
const LINEAGE_MAX_DEPTH = "25";

/** `GET /api/v1/lineage/graph` → everything, or what is connected to one node. */
export function getLineageGraph(
  focusNodeId: string | null,
  direction: LineageDirection,
): Promise<LineageGraphDto> {
  const query =
    focusNodeId === null
      ? ""
      : `?${new URLSearchParams({ focusNodeId, direction, maxDepth: LINEAGE_MAX_DEPTH }).toString()}`;
  return request<LineageGraphDto>(`/lineage/graph${query}`, { method: "GET" });
}

/** `GET /api/v1/lineage/impact` → what a change of this node affects. */
export function getLineageImpact(nodeId: string): Promise<ImpactAnalysisDto> {
  const query = new URLSearchParams({ nodeId, maxDepth: LINEAGE_MAX_DEPTH });
  return request<ImpactAnalysisDto>(`/lineage/impact?${query.toString()}`, { method: "GET" });
}

// ---------------------------------------------------------------------------
// Spec 02 M3b — dbt Projects, Runs, Nodes & Warehouse Data Contracts
// ---------------------------------------------------------------------------

export type DbtSourceMode = "managed_bundle" | "local_path";
export type DbtCommand =
  | "parse"
  | "compile"
  | "run"
  | "test"
  | "build"
  | "seed"
  | "artifact_import";
export type DbtRunStatus = "queued" | "running" | "success" | "failed" | "cancelled";
export type DbtRuntimeMode = "preprovisioned_python" | "managed_uv" | "unavailable";

export interface DbtRuntimeStatusDto {
  available: boolean;
  mode: DbtRuntimeMode;
  offlineMode: boolean;
  pythonVersion: string | null;
  dbtCoreVersion: string | null;
  installedAdapters: string[];
  lastError: string | null;
}

export interface DbtProjectDto extends DbtProjectRefDto {
  sourceMode: DbtSourceMode;
  localPath: string | null;
  bundleHash: string | null;
  dbtProjectName: string | null;
  targetConnectorId: string;
  targetConnectorType: string;
  targetSchema: string;
  threads: number;
  timeoutSecs: number;
  allowNetworkPackages: boolean;
  description: string;
  owner: UserRefDto;
  nodeCount: number;
  lastManifestAt: string | null;
  lastRunStatus: DbtRunStatus | null;
  createdAt: string;
  updatedAt: string;
}

export interface CreateDbtProjectRequest {
  name: string;
  sourceMode: DbtSourceMode;
  localPath?: string;
  targetConnectorId: string;
  targetSchema: string;
  threads?: number;
  timeoutSecs?: number;
  allowNetworkPackages?: boolean;
  description?: string;
}

export interface UpdateDbtProjectRequest {
  name?: string;
  localPath?: string;
  targetConnectorId?: string;
  targetSchema?: string;
  threads?: number;
  timeoutSecs?: number;
  allowNetworkPackages?: boolean;
  description?: string;
}

export interface DbtNodeColumnDto {
  name: string;
  dataType: string | null;
  description: string | null;
  notNull: boolean;
  unique: boolean;
  acceptedValues: string[] | null;
}

export interface DbtNodeLastResultDto {
  status: string;
  executionTimeMs: number;
  rowsAffected: number | null;
  failures: number | null;
  message: string | null;
}

export interface DbtNodeDto {
  uniqueId: string;
  resourceType: "model" | "source" | "seed" | "snapshot" | "test";
  packageName: string;
  name: string;
  databaseName: string | null;
  schemaName: string;
  relationName: string;
  materialization: string | null;
  description: string | null;
  tags: string[];
  contractEnforced: boolean;
  dependsOn: string[];
  compiledSql: string | null;
  rawSql: string | null;
  columns: DbtNodeColumnDto[];
  lastResult: DbtNodeLastResultDto | null;
}

export interface DbtRunSummaryDto {
  id: string;
  projectId: string;
  runSeq: number;
  command: DbtCommand;
  status: DbtRunStatus;
  modelsSucceeded: number;
  modelsFailed: number;
  testsPassed: number;
  testsFailed: number;
  errorSummary: string | null;
  startedAt: string | null;
  finishedAt: string | null;
  createdAt: string;
}

export interface DbtRunNodeResultDto {
  uniqueId: string;
  resourceType: string;
  status: string;
  executionTimeMs: number;
  rowsAffected: number | null;
  failures: number | null;
  message: string | null;
}

export interface DbtRunDetailDto extends DbtRunSummaryDto {
  selectExpr: string | null;
  excludeExpr: string | null;
  fullRefresh: boolean;
  logTail: string;
  nodeResults: DbtRunNodeResultDto[];
}

export interface TriggerDbtRunRequest {
  command: Exclude<DbtCommand, "artifact_import">;
  select?: string;
  exclude?: string;
  fullRefresh?: boolean;
  timeoutSecs?: number;
}

export type ContractTargetType = "dataset" | "dbt_model";

export interface ContractViolationDto {
  column: string | null;
  rule: string;
  expected: string;
  actual: string;
  violationCount: number;
}

export interface ContractCheckRunDto {
  id: string;
  targetType: ContractTargetType;
  targetId: string;
  passed: boolean;
  rowCountChecked: number;
  violations: ContractViolationDto[];
  elapsedMs: number;
  checkedBy: string;
  checkedAt: string;
}

/** `GET /api/v1/dbt/runtime` */
export function getDbtRuntime(): Promise<DbtRuntimeStatusDto> {
  return request<DbtRuntimeStatusDto>("/dbt/runtime", { method: "GET" });
}

/** `GET /api/v1/dbt-projects` (full project DTOs for the dbt screen). */
export async function listDbtProjectDetails(): Promise<DbtProjectDto[]> {
  const body = await request<{ projects: DbtProjectDto[] }>("/dbt-projects", { method: "GET" });
  return body.projects;
}

/** `POST /api/v1/dbt-projects` */
export function createDbtProject(payload: CreateDbtProjectRequest): Promise<DbtProjectDto> {
  return request<DbtProjectDto>("/dbt-projects", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

/** `PATCH /api/v1/dbt-projects/:id` */
export function updateDbtProject(
  id: string,
  payload: UpdateDbtProjectRequest,
): Promise<DbtProjectDto> {
  return request<DbtProjectDto>(`/dbt-projects/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify(payload),
  });
}

/** `DELETE /api/v1/dbt-projects/:id` */
export function deleteDbtProject(id: string): Promise<void> {
  return request<void>(`/dbt-projects/${encodeURIComponent(id)}`, { method: "DELETE" });
}

/** `POST /api/v1/dbt-projects/:id/bundle` */
export function uploadDbtBundle(id: string, file: File): Promise<DbtProjectDto> {
  const body = new FormData();
  body.append("file", file);
  return request<DbtProjectDto>(
    `/dbt-projects/${encodeURIComponent(id)}/bundle`,
    { method: "POST", body },
    LONG_REQUEST_TIMEOUT_MS,
  );
}

/** `POST /api/v1/dbt-projects/:id/artifacts` */
export function importDbtArtifacts(
  id: string,
  manifest: File,
  runResults?: File | null,
): Promise<DbtRunSummaryDto> {
  const body = new FormData();
  body.append("manifest", manifest);
  if (runResults) {
    body.append("runResults", runResults);
  }
  return request<DbtRunSummaryDto>(
    `/dbt-projects/${encodeURIComponent(id)}/artifacts`,
    { method: "POST", body },
    LONG_REQUEST_TIMEOUT_MS,
  );
}

/** `GET /api/v1/dbt-projects/:id/nodes` */
export async function listDbtNodes(id: string): Promise<DbtNodeDto[]> {
  const body = await request<{ nodes: DbtNodeDto[] }>(
    `/dbt-projects/${encodeURIComponent(id)}/nodes`,
    { method: "GET" },
  );
  return body.nodes;
}

/** `POST /api/v1/dbt-projects/:id/runs` */
export function triggerDbtRun(
  id: string,
  payload: TriggerDbtRunRequest,
): Promise<DbtRunSummaryDto> {
  return request<DbtRunSummaryDto>(`/dbt-projects/${encodeURIComponent(id)}/runs`, {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

/** `GET /api/v1/dbt-projects/:id/runs` */
export async function listDbtRuns(id: string, limit = 20): Promise<DbtRunSummaryDto[]> {
  const query = new URLSearchParams({ limit: String(limit) });
  const body = await request<{ runs: DbtRunSummaryDto[] }>(
    `/dbt-projects/${encodeURIComponent(id)}/runs?${query.toString()}`,
    { method: "GET" },
  );
  return body.runs;
}

/** `GET /api/v1/dbt-runs/:runId` */
export function getDbtRun(runId: string): Promise<DbtRunDetailDto> {
  return request<DbtRunDetailDto>(`/dbt-runs/${encodeURIComponent(runId)}`, { method: "GET" });
}

/** `POST /api/v1/dbt-runs/:runId/cancel` */
export function cancelDbtRun(runId: string): Promise<DbtRunSummaryDto> {
  return request<DbtRunSummaryDto>(`/dbt-runs/${encodeURIComponent(runId)}/cancel`, {
    method: "POST",
  });
}

/** `POST /api/v1/contracts/check` */
export function runContractCheck(
  targetType: ContractTargetType,
  targetId: string,
): Promise<ContractCheckRunDto> {
  return request<ContractCheckRunDto>(
    "/contracts/check",
    {
      method: "POST",
      body: JSON.stringify({ targetType, targetId }),
    },
    LONG_REQUEST_TIMEOUT_MS,
  );
}

/** `GET /api/v1/contracts/checks` */
export async function listContractChecks(
  targetType: ContractTargetType,
  targetId: string,
  limit = 20,
): Promise<ContractCheckRunDto[]> {
  const query = new URLSearchParams({ targetType, targetId, limit: String(limit) });
  const body = await request<{ runs: ContractCheckRunDto[] }>(
    `/contracts/checks?${query.toString()}`,
    { method: "GET" },
  );
  return body.runs;
}
