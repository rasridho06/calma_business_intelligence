import assert from "node:assert/strict";
import test from "node:test";

import { formatInZone } from "../src/scheduleTime.ts";

test("shows a time in the zone of the schedule", () => {
  const iso = "2027-01-04T23:00:00.000Z";
  assert.equal(formatInZone(iso, "UTC"), "Mon 2027-01-04 23:00");
  assert.equal(formatInZone(iso, "Asia/Jakarta"), "Tue 2027-01-05 06:00");
  assert.equal(formatInZone("2027-07-01T00:00:00Z", "UTC"), "Thu 2027-07-01 00:00");
});

test("a zone that the browser does not know falls back to UTC", () => {
  assert.equal(formatInZone("2027-01-04T23:00:00Z", "Mars/Base"), "Mon 2027-01-04 23:00 UTC");
});
