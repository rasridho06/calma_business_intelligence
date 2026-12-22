// Unit tests for the BI Studio Undo/Redo stack (`FR-16`, `AC-11`).
// Run with: npm run test:unit  (node --test, native TypeScript type stripping).
import assert from "node:assert/strict";
import { test } from "node:test";

import {
  DEFAULT_COALESCE_WINDOW_MS,
  DEFAULT_UNDO_CAPACITY,
  applyDraftMutation,
  createUndoRedoState,
  redoDraft,
  undoDraft,
} from "../src/undoRedo.ts";

test("capacity defaults to 100 and never drops below the FR-16 floor of 50", () => {
  assert.equal(createUndoRedoState(0).capacity, DEFAULT_UNDO_CAPACITY);
  assert.equal(DEFAULT_UNDO_CAPACITY, 100);
  assert.equal(createUndoRedoState(0, 10).capacity, 50);
});

test("same coalesceKey within 400 ms collapses into one undo step", () => {
  assert.equal(DEFAULT_COALESCE_WINDOW_MS, 400);
  let s = createUndoRedoState(6);
  s = applyDraftMutation(s, 1, "layout:sales:chart-b:w", 1_000);
  s = applyDraftMutation(s, 12, "layout:sales:chart-b:w", 1_000 + 400);
  assert.deepEqual(s.past, [6]);
  assert.equal(s.present, 12);
  s = undoDraft(s);
  assert.equal(s.present, 6);
  assert.deepEqual(s.past, []);
});

test("coalescing window expires after 400 ms", () => {
  let s = createUndoRedoState(6);
  s = applyDraftMutation(s, 1, "k", 1_000);
  s = applyDraftMutation(s, 12, "k", 1_000 + 401);
  assert.deepEqual(s.past, [6, 1]);
});

test("coalescing slides with each mutation in a burst", () => {
  let s = createUndoRedoState(0);
  s = applyDraftMutation(s, 1, "k", 1_000);
  s = applyDraftMutation(s, 2, "k", 1_300);
  s = applyDraftMutation(s, 3, "k", 1_600);
  assert.deepEqual(s.past, [0]);
  assert.equal(s.present, 3);
});

test("different keys or no key never coalesce", () => {
  let s = createUndoRedoState(0);
  s = applyDraftMutation(s, 1, "layout:sales:chart-a:x", 1_000);
  s = applyDraftMutation(s, 2, "layout:sales:chart-b:w", 1_010);
  s = applyDraftMutation(s, 3, undefined, 1_020);
  s = applyDraftMutation(s, 4, undefined, 1_030);
  assert.deepEqual(s.past, [0, 1, 2, 3]);
});

test("undo breaks a coalescing burst", () => {
  let s = createUndoRedoState(0);
  s = applyDraftMutation(s, 1, "k", 1_000);
  s = undoDraft(s);
  s = applyDraftMutation(s, 2, "k", 1_100);
  assert.deepEqual(s.past, [0]);
  assert.equal(s.present, 2);
});

test("past is capped at capacity, dropping the oldest snapshots", () => {
  let s = createUndoRedoState(0, 50);
  for (let i = 1; i <= 60; i += 1) {
    s = applyDraftMutation(s, i, undefined, i * 1_000);
  }
  assert.equal(s.past.length, 50);
  assert.equal(s.past[0], 10);
  assert.equal(s.present, 60);
  for (let i = 0; i < 50; i += 1) {
    s = undoDraft(s);
  }
  assert.equal(s.present, 10);
  assert.equal(undoDraft(s), s, "undo past the cap is a no-op");
});

test("a new mutation after undo clears the redo future", () => {
  let s = createUndoRedoState(0);
  s = applyDraftMutation(s, 1, undefined, 1_000);
  s = applyDraftMutation(s, 2, undefined, 2_000);
  s = undoDraft(s);
  assert.deepEqual(s.future, [2]);
  s = applyDraftMutation(s, 9, undefined, 3_000);
  assert.deepEqual(s.future, []);
  assert.equal(redoDraft(s), s, "redo with empty future is a no-op");
});

test("a coalesced mutation after undo also clears the future", () => {
  let s = createUndoRedoState(0);
  s = applyDraftMutation(s, 1, "k", 1_000);
  s = applyDraftMutation(s, 2, undefined, 2_000);
  s = undoDraft(s);
  s = applyDraftMutation(s, 5, "k", 2_100);
  assert.deepEqual(s.future, []);
});

test("redo replays in order and trims past at capacity", () => {
  let s = createUndoRedoState(0, 50);
  for (let i = 1; i <= 50; i += 1) {
    s = applyDraftMutation(s, i, undefined, i * 1_000);
  }
  // past = [0..49], present = 50
  s = undoDraft(s);
  s = undoDraft(s);
  assert.equal(s.present, 48);
  assert.deepEqual(s.future, [49, 50]);
  s = redoDraft(s);
  assert.equal(s.present, 49);
  s = redoDraft(s);
  assert.equal(s.present, 50);
  assert.equal(s.past.length, 50);
  assert.equal(s.past[0], 0);
  // One more mutation pushes past over capacity: the oldest (0) is dropped.
  s = applyDraftMutation(s, 51, undefined, 99_000);
  assert.equal(s.past.length, 50);
  assert.equal(s.past[0], 1);
});

test("future is capped at capacity when undoing", () => {
  let s = createUndoRedoState(0, 50);
  for (let i = 1; i <= 50; i += 1) {
    s = applyDraftMutation(s, i, undefined, i * 1_000);
  }
  for (let i = 0; i < 50; i += 1) {
    s = undoDraft(s);
  }
  assert.equal(s.present, 0);
  assert.equal(s.future.length, 50);
  assert.equal(s.future[0], 1);
  assert.equal(s.future[49], 50);
});
