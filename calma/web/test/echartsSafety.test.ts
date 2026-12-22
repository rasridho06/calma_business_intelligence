// Unit tests for the ECharts tooltip XSS guard (final fix wave C2).
// Run with: npm run test:unit  (node --test, native TypeScript type stripping).
import assert from "node:assert/strict";
import { test } from "node:test";

import { withSafeTooltip } from "../src/echartsSafety.ts";

test("forces richText tooltip and drops HTML formatter strings", () => {
  const out = withSafeTooltip({
    color: ["#5470c6"],
    tooltip: { trigger: "item", formatter: "<img src=x onerror=alert(1)>" },
  });
  assert.deepEqual(out, {
    color: ["#5470c6"],
    tooltip: { trigger: "item", renderMode: "richText" },
  });
});

test("keeps plain formatter templates and other options", () => {
  const out = withSafeTooltip({
    legend: { top: 0 },
    tooltip: { trigger: "axis", formatter: "{b}: {c}", renderMode: "html" },
  });
  assert.deepEqual(out, {
    legend: { top: 0 },
    tooltip: { trigger: "axis", formatter: "{b}: {c}", renderMode: "richText" },
  });
});

test("handles tooltip arrays and leaves options without tooltip untouched", () => {
  const out = withSafeTooltip({ tooltip: [{ formatter: "a>b" }, { show: true }] });
  assert.deepEqual(out, {
    tooltip: [{ renderMode: "richText" }, { show: true, renderMode: "richText" }],
  });
  const plain = { xAxis: { type: "category" } };
  assert.equal(withSafeTooltip(plain), plain);
});
