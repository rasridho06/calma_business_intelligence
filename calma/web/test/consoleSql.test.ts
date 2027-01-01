// Unit tests for the Query Console text helpers (Spec 04 AC-2, AC-3, AC-6, AC-8).
// Run with: npm run test:unit
import assert from "node:assert/strict";
import { test } from "node:test";

import { CompletionContext } from "@codemirror/autocomplete";
import type { CompletionResult } from "@codemirror/autocomplete";
import { schemaCompletionSource, sql } from "@codemirror/lang-sql";
import { EditorState } from "@codemirror/state";

import type { DiscoveredTableDto } from "../src/api.ts";
import { loadDraft } from "../src/console/draft.ts";
import {
  completionConfig,
  dialectFor,
  errorOffset,
  isNumericType,
  quoteIdentifier,
  runTarget,
  sortRows,
  tableReference,
  toDelimited,
} from "../src/console/sqlText.ts";

const pg = dialectFor("postgres");
const at = (doc: string, cursor: number, dialect = pg) => runTarget(doc, cursor, cursor, dialect)?.text;

test("AC-3: runs the statement at the cursor or the selection", () => {
  const doc = "SELECT 1; SELECT ';' AS s -- ; end";
  assert.equal(at(doc, doc.indexOf("AS s")), "SELECT ';' AS s");
  assert.equal(at(doc, 3), "SELECT 1");
  assert.equal(at(doc, doc.length), "SELECT ';' AS s");
  assert.deepEqual(runTarget(doc, 0, 8, pg), { text: "SELECT 1", from: 0, isSelection: true });
});

test("semicolons in quotes, comments and dialect strings do not split", () => {
  for (const doc of ['SELECT "a;b" FROM t', "SELECT 1 /* ; */", "SELECT $$a;b$$", "SELECT $x$a;b$x$"]) {
    assert.equal(at(`${doc}; SELECT 2`, 2), doc);
  }
  const ch = dialectFor("clickhouse");
  for (const doc of ["SELECT `a;b`", "SELECT 'a\\';b'"]) {
    assert.equal(at(`${doc}; SELECT 2`, 2, ch), doc);
  }
  assert.equal(at("-- only a comment", 3), undefined);
  assert.equal(at(";;", 1), undefined);
});

test("AC-6: places a parser position inside the sent text", () => {
  const doc = "SELECT 0;\n\n  SELECT 1\n  FORM t";
  const target = runTarget(doc, doc.indexOf("FORM"), doc.indexOf("FORM"), pg);
  assert.ok(target);
  const offset = errorOffset("found: FORM at Line: 2, Column: 3", target.text);
  assert.equal(doc.slice(target.from + (offset ?? 0)), "FORM t");
  assert.equal(errorOffset("at Line: 1, Column: 4", "'😀' x"), 4);
  assert.equal(errorOffset("timeout", doc), null);
});

test("AC-8: escapes CSV and blocks formulas but not numbers", () => {
  const columns = ["t", "q", "n", "d"].map((name, i) => ({ name, arrowType: i < 2 ? "Utf8" : "Decimal" }));
  assert.equal(
    toDelimited(columns, [["=1+1", 'a,"b"\nc', null, "-5"]], ","),
    't,q,n,d\r\n\'=1+1,"a,""b""\nc",,-5\r\n',
  );
  assert.equal(toDelimited([{ name: "n", arrowType: "Int64" }], [[-5]], "\t"), "n\r\n-5\r\n");
  assert.equal(toDelimited([{ name: "t", arrowType: "Utf8" }], [["@x"]], ","), "t\r\n'@x\r\n");
});

test("an interval is not a number", () => {
  assert.ok(isNumericType("Int64") && isNumericType("Decimal") && isNumericType("Float32"));
  assert.ok(!isNumericType("Interval"));
});

test("a damaged stored draft does not break the console", () => {
  const stored = JSON.stringify({ sql: null, maxRows: 7, timeoutSeconds: "x" });
  Object.assign(globalThis, { window: { localStorage: { getItem: () => stored } } });
  assert.deepEqual(loadDraft("u"), { connectorId: "", sql: {}, maxRows: 1000, timeoutSeconds: 30 });
});

test("sorts numbers as numbers with NULL last", () => {
  const rows = [["10"], [null], ["-2"], ["9"]];
  assert.deepEqual(sortRows(rows, 0, "Decimal", false), [["-2"], ["9"], ["10"], [null]]);
  assert.deepEqual(sortRows(rows, 0, "Decimal", true), [["10"], ["9"], ["-2"], [null]]);
});

test("FR-2: quotes identifiers and qualifies only other schemas", () => {
  assert.equal(quoteIdentifier('a"b', "postgres"), '"a""b"');
  assert.equal(quoteIdentifier("a`b", "clickhouse"), "`a``b`");
  const pgc = { type: "postgres", database: "db", schema: null };
  assert.equal(tableReference({ schemaName: "public", name: "orders" }, pgc), '"orders"');
  assert.equal(tableReference({ schemaName: "sales", name: "orders" }, pgc), '"sales"."orders"');
});

const table = (name: string, isQueryable: boolean, columns: string[]): DiscoveredTableDto => ({
  id: name,
  schemaName: "public",
  name,
  tableType: "table",
  isQueryable,
  rowCount: null,
  columns: columns.map((c) => ({ name: c, dataType: "text", nullable: true, isPrimaryKey: false })),
});

function complete(doc: string, cursor: number, isAdmin = false): string[] {
  const config = completionConfig(
    [table("orders", true, ["order_id", "amount"]), table("salaries", false, ["pay"])],
    { type: "postgres", database: "db", schema: null },
    isAdmin,
  );
  const state = EditorState.create({ doc, extensions: [sql({ dialect: pg })] });
  const context = new CompletionContext(state, cursor, true);
  const sources = [schemaCompletionSource({ ...config, dialect: pg }), config.columns];
  return sources.flatMap((s) => (s(context) as CompletionResult | null)?.options.map((o) => o.label) ?? []);
}

test("AC-2: offers columns after an alias, also with text after the cursor", () => {
  assert.deepEqual(complete("SELECT o. FROM orders o", 9).sort(), ["amount", "order_id"]);
});

test("FR-3: an editor is not offered blocked tables or their columns", () => {
  assert.ok(complete("SELECT * FROM ", 14).includes("orders"));
  assert.ok(!complete("SELECT * FROM ", 14).includes("salaries"));
  assert.ok(!complete("SELECT pa", 9).includes("pay"));
  assert.ok(complete("SELECT pa", 9, true).includes("pay"));
});
