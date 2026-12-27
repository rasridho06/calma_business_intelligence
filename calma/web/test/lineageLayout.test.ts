import assert from "node:assert/strict";
import { test } from "node:test";

import { lineageColumns } from "../src/lineageLayout.ts";

const edge = (sourceNodeId: string, targetNodeId: string) => ({ sourceNodeId, targetNodeId });

test("a node stands to the right of all its predecessors", () => {
  const columns = lineageColumns(
    ["d", "a", "b", "c"],
    [edge("a", "d"), edge("a", "b"), edge("b", "c"), edge("c", "d")],
  );
  assert.deepEqual(Object.fromEntries(columns), { a: 0, b: 1, c: 2, d: 3 });
});

test("cycles end and nodes behind them are still placed", () => {
  const columns = lineageColumns(
    ["a", "b", "c", "x"],
    [edge("a", "b"), edge("b", "a"), edge("b", "c"), edge("x", "x")],
  );
  assert.deepEqual(Object.fromEntries(columns), { a: 0, b: 1, c: 2, x: 0 });
});
