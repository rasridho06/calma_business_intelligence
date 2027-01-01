// Draft of the Query Console, kept per user in the browser (Spec 04 FR-7,
// EC-5). No CodeMirror import here: `App.tsx` uses this file and must not pull
// the editor into the initial bundle.

export interface ConsoleDraft {
  connectorId: string;
  /** One draft text per connector. */
  sql: Record<string, string>;
  maxRows: number;
  timeoutSeconds: number;
}

export const ROW_LIMITS = [100, 1_000, 10_000, 50_000];
export const TIMEOUT_SECONDS = [5, 10, 30, 60];
export const EMPTY_DRAFT: ConsoleDraft = {
  connectorId: "",
  sql: {},
  maxRows: 1_000,
  timeoutSeconds: 30,
};

const key = (userId: string): string => `calma.console.${userId}`;

export function loadDraft(userId: string): ConsoleDraft {
  try {
    const raw: unknown = JSON.parse(window.localStorage.getItem(key(userId)) ?? "null");
    if (typeof raw !== "object" || raw === null) {
      return EMPTY_DRAFT;
    }
    // The stored value is not trusted: an old or damaged draft must not break the screen.
    const stored = raw as Partial<ConsoleDraft>;
    return {
      connectorId: typeof stored.connectorId === "string" ? stored.connectorId : "",
      sql: typeof stored.sql === "object" && stored.sql !== null ? stored.sql : {},
      maxRows: ROW_LIMITS.includes(stored.maxRows ?? 0) ? (stored.maxRows as number) : EMPTY_DRAFT.maxRows,
      timeoutSeconds: TIMEOUT_SECONDS.includes(stored.timeoutSeconds ?? 0)
        ? (stored.timeoutSeconds as number)
        : EMPTY_DRAFT.timeoutSeconds,
    };
  } catch {
    return EMPTY_DRAFT;
  }
}

/** Returns `false` when the browser refuses to store the draft. */
export function saveDraft(userId: string, draft: ConsoleDraft): boolean {
  try {
    window.localStorage.setItem(key(userId), JSON.stringify(draft));
    return true;
  } catch {
    return false;
  }
}

export function clearDraft(userId: string): void {
  try {
    window.localStorage.removeItem(key(userId));
  } catch {
    // Storage is blocked, so nothing was stored.
  }
}
