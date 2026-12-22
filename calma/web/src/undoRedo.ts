/**
 * Immutable client-side Undo/Redo history stack (`FR-16`, `AC-11`).
 *
 * Capacity defaults to 100 steps (exceeding the 50-step spec minimum). Rapid
 * mutations sharing the same `coalesceKey` within `400 ms` replace the
 * current snapshot instead of flooding the undo stack.
 */

export const DEFAULT_UNDO_CAPACITY = 100;
export const DEFAULT_COALESCE_WINDOW_MS = 400;

export interface UndoRedoState<T> {
  past: T[];
  present: T;
  future: T[];
  lastCommitted: T;
  capacity: number;
  lastCoalesceKey: string | null;
  lastCoalesceAtMs: number;
}

export function createUndoRedoState<T>(
  initial: T,
  capacity: number = DEFAULT_UNDO_CAPACITY,
): UndoRedoState<T> {
  const safeCapacity = Math.max(50, capacity);
  return {
    past: [],
    present: initial,
    future: [],
    lastCommitted: initial,
    capacity: safeCapacity,
    lastCoalesceKey: null,
    lastCoalesceAtMs: 0,
  };
}

export function applyDraftMutation<T>(
  state: UndoRedoState<T>,
  next: T,
  coalesceKey?: string,
  nowMs: number = Date.now(),
): UndoRedoState<T> {
  const shouldCoalesce =
    coalesceKey !== undefined &&
    coalesceKey.length > 0 &&
    state.lastCoalesceKey === coalesceKey &&
    nowMs - state.lastCoalesceAtMs <= DEFAULT_COALESCE_WINDOW_MS &&
    state.past.length > 0;

  if (shouldCoalesce) {
    return {
      ...state,
      present: next,
      future: [],
      lastCoalesceKey: coalesceKey,
      lastCoalesceAtMs: nowMs,
    };
  }

  const past = [...state.past, state.present];
  const trimmedPast =
    past.length > state.capacity ? past.slice(past.length - state.capacity) : past;

  return {
    ...state,
    past: trimmedPast,
    present: next,
    future: [],
    lastCoalesceKey: coalesceKey ?? null,
    lastCoalesceAtMs: nowMs,
  };
}

export function undoDraft<T>(state: UndoRedoState<T>): UndoRedoState<T> {
  if (state.past.length === 0) {
    return state;
  }
  const previous = state.past[state.past.length - 1] as T;
  const past = state.past.slice(0, state.past.length - 1);
  const future = [state.present, ...state.future].slice(0, state.capacity);
  return {
    ...state,
    past,
    present: previous,
    future,
    lastCoalesceKey: null,
    lastCoalesceAtMs: 0,
  };
}

export function redoDraft<T>(state: UndoRedoState<T>): UndoRedoState<T> {
  if (state.future.length === 0) {
    return state;
  }
  const next = state.future[0] as T;
  const future = state.future.slice(1);
  const past = [...state.past, state.present];
  const trimmedPast =
    past.length > state.capacity ? past.slice(past.length - state.capacity) : past;
  return {
    ...state,
    past: trimmedPast,
    present: next,
    future,
    lastCoalesceKey: null,
    lastCoalesceAtMs: 0,
  };
}

export function markCommitted<T>(
  state: UndoRedoState<T>,
  headSnapshot: T,
): UndoRedoState<T> {
  return {
    ...state,
    past: [],
    present: headSnapshot,
    future: [],
    lastCommitted: headSnapshot,
    lastCoalesceKey: null,
    lastCoalesceAtMs: 0,
  };
}

export function discardDrafts<T>(state: UndoRedoState<T>): UndoRedoState<T> {
  return {
    ...state,
    past: [],
    present: state.lastCommitted,
    future: [],
    lastCoalesceKey: null,
    lastCoalesceAtMs: 0,
  };
}
