import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";
import type { FormEvent } from "react";

import {
  ApiError,
  bootstrap,
  health,
  listConnectors,
  listUsers,
  login,
  logout,
  me,
} from "./api";
import type {
  ActivityTarget,
  BootstrapPayload,
  ConnectorDto,
  HealthDto,
  UserDto,
  UserRole,
  UserRoleValue,
} from "./api";
import { ActivityPanel } from "./ActivityPanel";
import { AlertsPanel } from "./AlertsPanel";
import { SchedulesPanel } from "./SchedulesPanel";
import { BiStudioPanel } from "./BiStudioPanel";
import { ConnectorsPanel } from "./ConnectorsPanel";
import { DbtPanel } from "./DbtPanel";
import { LineagePanel } from "./LineagePanel";
import { PublishedDashboardsView } from "./PublishedDashboardsView";
import { clearDraft } from "./console/draft.ts";
import { LoadBoundary } from "./console/LoadBoundary";
import { SyncPipelinesPanel } from "./SyncPipelinesPanel";

/** How often the health probe is refreshed (milliseconds). */
const HEALTH_POLL_MS = 15_000;

type SessionState = "loading" | "anonymous" | "authenticated";

/** The human-readable message of any thrown value. */
function errorMessage(error: unknown): string {
  if (error instanceof ApiError) {
    return error.message;
  }
  if (error instanceof Error) {
    return error.message;
  }
  return "an unexpected error occurred";
}

/** The role badge of the top bar. */
function RoleBadge({ role }: { role: UserRoleValue }): React.JSX.Element {
  const palette: Partial<Record<UserRole, string>> = {
    admin: "bg-indigo-100 text-indigo-800 ring-indigo-300",
    editor: "bg-emerald-100 text-emerald-800 ring-emerald-300",
    viewer: "bg-slate-100 text-slate-700 ring-slate-300",
  };
  // An unknown role (the backend types `role` as a plain string) is rendered
  // verbatim with the neutral palette instead of crashing the shell.
  const tone = palette[role as UserRole] ?? "bg-slate-100 text-slate-700 ring-slate-300";
  return (
    <span
      className={`inline-flex items-center rounded-full px-2.5 py-0.5 text-xs font-semibold uppercase tracking-wide ring-1 ${tone}`}
    >
      {role}
    </span>
  );
}

/** The health indicator of the top bar. */
function HealthIndicator({ health: probe }: { health: HealthDto | null }): React.JSX.Element {
  const ok = probe !== null && probe.status === "ok" && probe.db === "ok";
  const degraded = probe !== null && !ok;

  let label = "checking…";
  let dot = "bg-slate-400";
  let text = "text-slate-600";

  if (ok) {
    label = `healthy · v${probe.version}`;
    dot = "bg-emerald-500";
    text = "text-emerald-700";
  } else if (degraded) {
    label = `degraded · db ${probe.db}`;
    dot = "bg-amber-500";
    text = "text-amber-700";
  }

  return (
    <span
      className="inline-flex items-center gap-2 text-sm font-medium"
      title={probe ? `status ${probe.status}, db ${probe.db}` : "the health probe has not answered yet"}
    >
      <span aria-hidden="true" className={`h-2.5 w-2.5 rounded-full ${dot}`} />
      <span className={text}>{label}</span>
    </span>
  );
}

/** The sign-in form. */
function SignInForm({
  onSignedIn,
}: {
  onSignedIn: (user: UserDto) => void;
}): React.JSX.Element {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function onSubmit(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    setError(null);
    setBusy(true);
    try {
      const user = await login({ email, password });
      onSignedIn(user);
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form
      className="flex w-full max-w-md flex-col gap-4"
      onSubmit={(event) => {
        void onSubmit(event);
      }}
    >
      <div className="flex flex-col gap-1">
        <label className="text-sm font-medium text-slate-700" htmlFor="signin-email">
          Email
        </label>
        <input
          id="signin-email"
          name="email"
          type="email"
          autoComplete="username"
          required
          value={email}
          onChange={(event) => setEmail(event.target.value)}
          className="rounded-md border border-slate-300 bg-white px-3 py-2 text-sm text-slate-900 shadow-sm outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200"
        />
      </div>
      <div className="flex flex-col gap-1">
        <label className="text-sm font-medium text-slate-700" htmlFor="signin-password">
          Password
        </label>
        <input
          id="signin-password"
          name="password"
          type="password"
          autoComplete="current-password"
          required
          value={password}
          onChange={(event) => setPassword(event.target.value)}
          className="rounded-md border border-slate-300 bg-white px-3 py-2 text-sm text-slate-900 shadow-sm outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200"
        />
      </div>
      {error !== null && (
        <p
          role="alert"
          aria-live="assertive"
          className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700"
        >
          {error}
        </p>
      )}
      <button
        type="submit"
        disabled={busy}
        className="rounded-md bg-indigo-600 px-4 py-2 text-sm font-semibold text-white shadow-sm transition hover:bg-indigo-700 focus:outline-none focus:ring-2 focus:ring-indigo-300 focus:ring-offset-2 disabled:cursor-not-allowed disabled:opacity-60"
      >
        {busy ? "Signing in…" : "Sign in"}
      </button>
    </form>
  );
}

/** The first-run administrator bootstrap form. */
function BootstrapForm({
  onBootstrapped,
}: {
  onBootstrapped: (user: UserDto) => void;
}): React.JSX.Element {
  const [bootstrapToken, setBootstrapToken] = useState("");
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function onSubmit(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    setError(null);
    setBusy(true);
    const payload: BootstrapPayload = { bootstrapToken, name, email, password };
    try {
      await bootstrap(payload);
    } catch (cause) {
      setError(errorMessage(cause));
      setBusy(false);
      return;
    }
    try {
      // `POST /api/v1/auth/bootstrap` creates the first admin without issuing
      // a session cookie (`FR-4`/`FR-5`); sign in immediately so the browser
      // receives the `HttpOnly` session cookie before entering the workspace.
      const signedIn = await login({ email, password });
      onBootstrapped(signedIn);
    } catch (cause) {
      setError(
        `Administrator created, but automatic sign-in failed (${errorMessage(cause)}). Please sign in.`,
      );
    } finally {
      setBusy(false);
    }
  }

  const fieldClass =
    "rounded-md border border-slate-300 bg-white px-3 py-2 text-sm text-slate-900 shadow-sm outline-none focus:border-indigo-500 focus:ring-2 focus:ring-indigo-200";

  return (
    <form
      className="flex w-full max-w-md flex-col gap-4"
      onSubmit={(event) => {
        void onSubmit(event);
      }}
    >
      <p className="text-sm text-slate-600">
        The bootstrap creates the first administrator. The token is printed by the server on
        startup.
      </p>
      <div className="flex flex-col gap-1">
        <label className="text-sm font-medium text-slate-700" htmlFor="bootstrap-token">
          Bootstrap token
        </label>
        <input
          id="bootstrap-token"
          name="bootstrapToken"
          type="password"
          autoComplete="off"
          required
          value={bootstrapToken}
          onChange={(event) => setBootstrapToken(event.target.value)}
          className={fieldClass}
        />
      </div>
      <div className="flex flex-col gap-1">
        <label className="text-sm font-medium text-slate-700" htmlFor="bootstrap-name">
          Display name
        </label>
        <input
          id="bootstrap-name"
          name="name"
          type="text"
          autoComplete="name"
          required
          value={name}
          onChange={(event) => setName(event.target.value)}
          className={fieldClass}
        />
      </div>
      <div className="flex flex-col gap-1">
        <label className="text-sm font-medium text-slate-700" htmlFor="bootstrap-email">
          Email
        </label>
        <input
          id="bootstrap-email"
          name="email"
          type="email"
          autoComplete="username"
          required
          value={email}
          onChange={(event) => setEmail(event.target.value)}
          className={fieldClass}
        />
      </div>
      <div className="flex flex-col gap-1">
        <label className="text-sm font-medium text-slate-700" htmlFor="bootstrap-password">
          Password
        </label>
        <input
          id="bootstrap-password"
          name="password"
          type="password"
          autoComplete="new-password"
          required
          minLength={8}
          value={password}
          onChange={(event) => setPassword(event.target.value)}
          className={fieldClass}
        />
      </div>
      {error !== null && (
        <p
          role="alert"
          aria-live="assertive"
          className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700"
        >
          {error}
        </p>
      )}
      <button
        type="submit"
        disabled={busy}
        className="rounded-md bg-indigo-600 px-4 py-2 text-sm font-semibold text-white shadow-sm transition hover:bg-indigo-700 focus:outline-none focus:ring-2 focus:ring-indigo-300 focus:ring-offset-2 disabled:cursor-not-allowed disabled:opacity-60"
      >
        {busy ? "Creating the administrator…" : "Create the administrator"}
      </button>
    </form>
  );
}

/** The administration panel: the list of all users (administrators only). */
function UsersPanel({ user }: { user: UserDto }): React.JSX.Element {
  const [users, setUsers] = useState<UserDto[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      setUsers(await listUsers());
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  return (
    <section
      aria-labelledby="users-heading"
      className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm"
    >
      <div className="mb-4 flex items-center justify-between">
        <h2 id="users-heading" className="text-base font-semibold text-slate-900">
          Users
        </h2>
        <button
          type="button"
          onClick={() => {
            void refresh();
          }}
          disabled={busy}
          className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 shadow-sm transition hover:bg-slate-50 disabled:cursor-not-allowed disabled:opacity-60"
        >
          {busy ? "Refreshing…" : "Refresh"}
        </button>
      </div>

      {error !== null && (
        <p
          role="alert"
          aria-live="assertive"
          className="mb-3 rounded-md border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700"
        >
          {error}
        </p>
      )}

      {users !== null && users.length === 0 ? (
        <p className="text-sm text-slate-600">No users found.</p>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full border-collapse text-left text-sm">
            <caption className="sr-only">All registered users</caption>
            <thead>
              <tr className="border-b border-slate-200 text-xs uppercase tracking-wide text-slate-500">
                <th scope="col" className="py-2 pr-4 font-semibold">
                  Email
                </th>
                <th scope="col" className="py-2 pr-4 font-semibold">
                  Name
                </th>
                <th scope="col" className="py-2 pr-4 font-semibold">
                  Role
                </th>
                <th scope="col" className="py-2 pr-4 font-semibold">
                  Status
                </th>
                <th scope="col" className="py-2 font-semibold">
                  Created at
                </th>
              </tr>
            </thead>
            <tbody>
              {(users ?? []).map((row) => (
                <tr key={row.id} className="border-b border-slate-100 last:border-0">
                  <td className="py-2 pr-4 font-medium text-slate-900">{row.email}</td>
                  <td className="py-2 pr-4 text-slate-700">{row.name}</td>
                  <td className="py-2 pr-4">
                    <RoleBadge role={row.role} />
                  </td>
                  <td className="py-2 pr-4 text-slate-700">
                    {row.disabled ? "disabled" : "active"}
                  </td>
                  <td className="py-2 text-slate-700">{row.createdAt}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      <p className="mt-4 text-xs text-slate-500">
        Signed in as {user.email}. User management actions arrive in a later milestone.
      </p>
    </section>
  );
}

// The query console brings the code editor, so it is loaded on first use (NFR-3).
const QueryConsole = lazy(() => import("./QueryConsole").then((m) => ({ default: m.QueryConsole })));

/** The application shell. */
export function App(): React.JSX.Element {
  const [sessionState, setSessionState] = useState<SessionState>("loading");
  const [user, setUser] = useState<UserDto | null>(null);
  const [probe, setProbe] = useState<HealthDto | null>(null);
  const [showBootstrap, setShowBootstrap] = useState(false);
  const [sessionError, setSessionError] = useState<string | null>(null);
  const [signOutError, setSignOutError] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<
    "dashboards" | "bi" | "connectors" | "dbt" | "query" | "pipelines" | "schedules" | "lineage" | "activity" | "alerts" | "users"
  >("connectors");
  const [activityTarget, setActivityTarget] = useState<ActivityTarget | null>(null);
  const [connectors, setConnectors] = useState<ConnectorDto[]>([]);
  const [connectorsLoading, setConnectorsLoading] = useState(false);
  const [connectorsError, setConnectorsError] = useState<string | null>(null);

  const canWrite = user !== null && (user.role === "admin" || user.role === "editor");
  // BI Studio stays mounted (hidden) after its first visit so switching App tabs
  // keeps uncommitted drafts and the Undo/Redo stack (`OS-13`, `AC-11`).
  const [biOpened, setBiOpened] = useState(false);

  useEffect(() => {
    if (user === null) {
      setBiOpened(false);
    }
  }, [user]);

  useEffect(() => {
    if (user === null) {
      return;
    }
    if (!canWrite && activeTab !== "dashboards") {
      setActiveTab("dashboards");
    }
  }, [user, canWrite, activeTab]);

  // The sign-in screen unmounts BI Studio, whose uncommitted changes live only in memory.
  const biDirty = useRef(false);
  const onBiDirtyChange = useCallback((dirty: boolean) => {
    biDirty.current = dirty;
  }, []);
  const onSessionExpired = useCallback(() => {
    if (biDirty.current) {
      return false;
    }
    setUser(null);
    setSessionState("anonymous");
    setSessionError("Your session expired. Sign in again. Your query draft is kept.");
    return true;
  }, []);

  const showActivity = (target: ActivityTarget) => {
    setActivityTarget(target);
    setActiveTab("activity");
  };

  const refreshConnectors = useCallback(async () => {
    setConnectorsLoading(true);
    setConnectorsError(null);
    try {
      setConnectors(await listConnectors());
    } catch (cause) {
      setConnectorsError(errorMessage(cause));
    } finally {
      setConnectorsLoading(false);
    }
  }, []);

  useEffect(() => {
    if (canWrite) {
      void refreshConnectors();
    } else {
      setConnectors([]);
    }
  }, [canWrite, refreshConnectors]);

  const refreshHealth = useCallback(async () => {
    try {
      setProbe(await health());
    } catch {
      setProbe(null);
    }
  }, []);

  // The session state is resolved once on mount.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const current = await me();
        if (!cancelled) {
          setUser(current);
          setSessionState("authenticated");
        }
      } catch (cause) {
        if (!cancelled) {
          // A missing or expired session is not an error worth shouting about.
          if (cause instanceof ApiError && cause.status === 401) {
            setUser(null);
            setSessionState("anonymous");
          } else {
            setSessionError(errorMessage(cause));
            setSessionState("anonymous");
          }
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  // The health indicator is refreshed periodically.
  useEffect(() => {
    void refreshHealth();
    const timer = window.setInterval(() => {
      void refreshHealth();
    }, HEALTH_POLL_MS);
    return () => window.clearInterval(timer);
  }, [refreshHealth]);

  async function onSignOut(): Promise<void> {
    setSignOutError(null);
    try {
      await logout();
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) {
        // The server already considers the session absent or expired.
        clearDraft(user?.id ?? "");
        setUser(null);
        setSessionState("anonymous");
        return;
      }
      // The session cookie is still live when the logout call fails (for
      // example `403 FORBIDDEN` from the CSRF origin guard), so the local
      // session must stay untouched and the reason has to be shown.
      setSignOutError(errorMessage(cause));
      return;
    }
    clearDraft(user?.id ?? "");
    setUser(null);
    setSessionState("anonymous");
  }

  if (sessionState === "loading") {
    return (
      <main className="flex min-h-screen items-center justify-center bg-slate-50 text-sm text-slate-600">
        Loading Calma…
      </main>
    );
  }

  if (user === null) {
    return (
      <div className="flex min-h-screen flex-col bg-slate-50">
        <header className="border-b border-slate-200 bg-white">
          <div className="mx-auto flex max-w-5xl items-center justify-between px-6 py-4">
            <span className="text-lg font-bold tracking-tight text-slate-900">Calma</span>
            <HealthIndicator health={probe} />
          </div>
        </header>
        <main className="mx-auto flex w-full max-w-5xl flex-1 flex-col items-center justify-center gap-6 px-6 py-12">
          <div className="w-full rounded-lg border border-slate-200 bg-white p-8 shadow-sm">
            <div className="mb-6">
              <h1 className="text-xl font-semibold text-slate-900">
                {showBootstrap ? "First-run admin bootstrap" : "Sign in to Calma"}
              </h1>
              <p className="mt-1 text-sm text-slate-600">
                {showBootstrap
                  ? "Create the first administrator of this Calma instance."
                  : "Use your Calma account to access the control plane."}
              </p>
            </div>

            {sessionError !== null && (
              <p
                role="alert"
                aria-live="assertive"
                className="mb-4 rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800"
              >
                {sessionError}
              </p>
            )}

            {showBootstrap ? (
              <BootstrapForm
                onBootstrapped={(created) => {
                  setShowBootstrap(false);
                  setSignOutError(null);
                  setUser(created);
                  setSessionState("authenticated");
                }}
              />
            ) : (
              <SignInForm
                onSignedIn={(signedIn) => {
                  setSignOutError(null);
                  setSessionError(null);
                  setUser(signedIn);
                  setSessionState("authenticated");
                }}
              />
            )}

            <div className="mt-6 border-t border-slate-200 pt-4">
              <button
                type="button"
                onClick={() => setShowBootstrap((value) => !value)}
                className="text-sm font-medium text-indigo-700 underline-offset-2 hover:underline"
              >
                {showBootstrap
                  ? "Back to sign in"
                  : "First-run admin bootstrap"}
              </button>
            </div>
          </div>
        </main>
      </div>
    );
  }

  return (
    <div className="flex min-h-screen flex-col bg-slate-50">
      <header className="border-b border-slate-200 bg-white">
        <div className="mx-auto flex max-w-6xl items-center justify-between gap-4 px-6 py-4">
          <span className="text-lg font-bold tracking-tight text-slate-900">Calma</span>
          <div className="flex items-center gap-4">
            <HealthIndicator health={probe} />
            <span className="text-sm text-slate-700">{user.email}</span>
            <RoleBadge role={user.role} />
            <button
              type="button"
              onClick={() => {
                void onSignOut();
              }}
              className="rounded-md border border-slate-300 bg-white px-3 py-1.5 text-sm font-medium text-slate-700 shadow-sm transition hover:bg-slate-50"
            >
              Sign out
            </button>
          </div>
        </div>
      </header>
      <main className="mx-auto flex w-full max-w-6xl flex-1 flex-col gap-6 px-6 py-8">
        {signOutError !== null && (
          <p
            role="alert"
            aria-live="assertive"
            className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700"
          >
            {signOutError}
          </p>
        )}
        <section className="rounded-lg border border-slate-200 bg-white p-5 shadow-sm">
          <div className="flex flex-wrap items-center justify-between gap-4">
            <div>
              <h1 className="text-base font-semibold text-slate-900">Welcome, {user.name}</h1>
              <p className="mt-1 text-sm text-slate-600">
                You are signed in as {user.email} with the {user.role} role.
              </p>
            </div>
            <nav aria-label="Workspace sections" className="flex flex-wrap items-center gap-2">
              {/* Data flow first (load, explore, model, show), then operations and admin. */}
              {canWrite && (
                <>
                  <button
                    type="button"
                    onClick={() => setActiveTab("connectors")}
                    aria-current={activeTab === "connectors" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "connectors"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    Connectors
                  </button>
                  <button
                    type="button"
                    onClick={() => setActiveTab("pipelines")}
                    aria-current={activeTab === "pipelines" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "pipelines"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    Sync Pipelines
                  </button>
                  <button
                    type="button"
                    onClick={() => setActiveTab("dbt")}
                    aria-current={activeTab === "dbt" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "dbt"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    dbt
                  </button>
                  <button
                    type="button"
                    onClick={() => setActiveTab("query")}
                    aria-current={activeTab === "query" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "query"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    Query Console
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setBiOpened(true);
                      setActiveTab("bi");
                    }}
                    aria-current={activeTab === "bi" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "bi"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    BI Studio
                  </button>
                </>
              )}
              <button
                type="button"
                onClick={() => setActiveTab("dashboards")}
                aria-current={activeTab === "dashboards" || !canWrite ? "page" : undefined}
                className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                  activeTab === "dashboards" || !canWrite
                    ? "bg-indigo-600 text-white"
                    : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                }`}
              >
                Dashboards
              </button>
              {canWrite && (
                <>
                  <span aria-hidden="true" className="mx-1 h-5 w-px bg-slate-300" />
                  <button
                    type="button"
                    onClick={() => setActiveTab("schedules")}
                    aria-current={activeTab === "schedules" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "schedules"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    Schedules
                  </button>
                  <button
                    type="button"
                    onClick={() => setActiveTab("lineage")}
                    aria-current={activeTab === "lineage" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "lineage"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    Lineage
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      setActivityTarget(null);
                      setActiveTab("activity");
                    }}
                    aria-current={activeTab === "activity" ? "page" : undefined}
                    className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                      activeTab === "activity"
                        ? "bg-indigo-600 text-white"
                        : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                    }`}
                  >
                    Activity
                  </button>
                  {user.role === "admin" && (
                    <button
                      type="button"
                      onClick={() => setActiveTab("alerts")}
                      aria-current={activeTab === "alerts" ? "page" : undefined}
                      className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                        activeTab === "alerts"
                          ? "bg-indigo-600 text-white"
                          : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                      }`}
                    >
                      Alerts
                    </button>
                  )}
                  {user.role === "admin" && (
                    <button
                      type="button"
                      onClick={() => setActiveTab("users")}
                      aria-current={activeTab === "users" ? "page" : undefined}
                      className={`rounded-md px-3 py-1.5 text-sm font-medium transition ${
                        activeTab === "users"
                          ? "bg-indigo-600 text-white"
                          : "border border-slate-300 bg-white text-slate-700 hover:bg-slate-50"
                      }`}
                    >
                      Users
                    </button>
                  )}
                </>
              )}
            </nav>
          </div>
        </section>

        {(activeTab === "dashboards" || !canWrite) && <PublishedDashboardsView />}
        {canWrite && biOpened && (
          <div hidden={activeTab !== "bi"}>
            <BiStudioPanel connectors={connectors} active={activeTab === "bi"} onDirtyChange={onBiDirtyChange} />
          </div>
        )}
        {canWrite && activeTab === "connectors" && (
          <ConnectorsPanel
            user={user}
            connectors={connectors}
            loading={connectorsLoading}
            error={connectorsError}
            onRefresh={refreshConnectors}
          />
        )}
        {canWrite && activeTab === "query" && (
          <LoadBoundary>
            <Suspense fallback={<p className="text-sm text-slate-600">Loading the query console…</p>}>
              <QueryConsole
                connectors={connectors}
                loading={connectorsLoading}
                userId={user.id}
                isAdmin={user.role === "admin"}
                onSessionExpired={onSessionExpired}
              />
            </Suspense>
          </LoadBoundary>
        )}
        {canWrite && activeTab === "pipelines" && (
          <SyncPipelinesPanel
            user={user}
            connectors={connectors}
            onShowActivity={showActivity}
          />
        )}
        {canWrite && activeTab === "dbt" && (
          <DbtPanel
            user={user}
            connectors={connectors}
            onShowActivity={showActivity}
          />
        )}
        {canWrite && activeTab === "schedules" && (
          <SchedulesPanel user={user} onShowActivity={showActivity} />
        )}
        {canWrite && activeTab === "lineage" && <LineagePanel />}
        {canWrite && activeTab === "activity" && (
          <ActivityPanel target={activityTarget} onTarget={setActivityTarget} />
        )}
        {user.role === "admin" && activeTab === "alerts" && <AlertsPanel />}
        {user.role === "admin" && activeTab === "users" && <UsersPanel user={user} />}
      </main>
    </div>
  );
}

export default App;
