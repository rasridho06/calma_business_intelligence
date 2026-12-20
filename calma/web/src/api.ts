/**
 * Typed client for the Calma control-plane API (`/api/v1`).
 *
 * Every request is same-origin and carries the `HttpOnly` session cookie, so
 * the wrapper always sends `credentials: "include"`. No token is ever stored
 * in `localStorage` and nothing about the session is logged.
 */

/** Base path of the API, always relative to the origin root. */
const API_BASE = "/api/v1";

/** The roles the backend can assign (`UserRole` in the spec). */
export type UserRole = "admin" | "editor" | "viewer";

/**
 * The role of a user as it arrives from the API.
 *
 * The backend types `UserDto.role` as a plain `String`, so an unknown role
 * must never crash the UI: it is carried through as its raw string and the
 * UI renders it verbatim while hiding role-gated panels.
 */
export type UserRoleValue = UserRole | (string & {});

/** The roles the backend is expected to assign. */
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

/** The body of `POST /api/v1/auth/bootstrap` (camelCase on the wire). */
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

/**
 * A failed API call.
 *
 * `code` is the backend error code of the envelope (`UNAUTHORIZED`,
 * `VALIDATION_ERROR`, `RATE_LIMITED`, ...), `message` is the human-readable
 * message the UI shows to the user.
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
 * Perform an API request.
 *
 * - always sends the session cookie (`credentials: "include"`),
 * - sends `Content-Type: application/json` for JSON bodies,
 * - turns the backend error envelope into a typed {@link ApiError}.
 */
async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers);
  headers.set("Accept", "application/json");
  if (init?.body !== undefined && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  const response = await fetch(`${API_BASE}${path}`, {
    ...init,
    headers,
    credentials: "include",
  });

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
}

/** Convert a failed response into a typed {@link ApiError}. */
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
    // A non-JSON body (for example a proxy error page) keeps the defaults.
  }

  return new ApiError(code, message, response.status, details);
}

/**
 * Normalise the wire representation of a user into a {@link UserDto}.
 *
 * The backend serialises `role` as a plain string, so an unexpected value is
 * kept verbatim instead of being forced into the {@link UserRole} union.
 */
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
  return request<HealthDto>("/health", { method: "GET" });
}

/** `GET /api/v1/auth/me` → the current `UserDto`; rejects with `401`. */
export function me(): Promise<UserDto> {
  return request<unknown>("/auth/me", { method: "GET" }).then(toUserDto);
}

/**
 * `POST /api/v1/auth/bootstrap` — creates the first administrator.
 *
 * The wire body is `{ bootstrapToken, name, email, password }`.
 */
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

/**
 * `POST /api/v1/auth/login` — sets the session cookie.
 *
 * The wire body is `{ email, password }`.
 */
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

/** `GET /api/v1/users` → every user (administrators only). */
export function listUsers(): Promise<UserDto[]> {
  return request<unknown[]>("/users", { method: "GET" }).then((rows) =>
    Array.isArray(rows) ? rows.map(toUserDto) : [],
  );
}
