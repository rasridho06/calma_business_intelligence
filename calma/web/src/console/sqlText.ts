// Pure SQL text helpers of the Query Console (Spec 04 FR-2 to FR-5, FR-8, FR-11).
import { syntaxTree } from "@codemirror/language";
import type { CompletionSource } from "@codemirror/autocomplete";
import { PostgreSQL, SQLDialect, StandardSQL } from "@codemirror/lang-sql";

import type { DiscoveredTableDto } from "../api.ts";
import { isNumericType } from "./cells.ts";

export { isNumericType };

export interface ConnectorShape {
  type: string;
  database: string | null;
  schema: string | null;
}

// `StandardSQL.spec` is empty, so the base keyword list comes from PostgreSQL.
const CLICKHOUSE = SQLDialect.define({
  ...StandardSQL.spec,
  backslashEscapes: true,
  doubleDollarQuotedStrings: true,
  identifierQuotes: '`"',
  keywords: `${PostgreSQL.spec.keywords} prewhere final sample settings format global array engine`,
  types: `${PostgreSQL.spec.types} string uint8 uint16 uint32 uint64 int8 int16 int32 int64 float32 float64 datetime64 lowcardinality nullable`,
});
const DATAFUSION = SQLDialect.define({
  ...StandardSQL.spec,
  doubleDollarQuotedStrings: true,
  keywords: `${PostgreSQL.spec.keywords} exclude replace qualify`,
  types: `${PostgreSQL.spec.types}`,
});

export function dialectFor(connectorType: string): SQLDialect {
  if (connectorType === "postgres") {
    return PostgreSQL;
  }
  return connectorType === "clickhouse" ? CLICKHOUSE : DATAFUSION;
}

export function quoteIdentifier(name: string, connectorType: string): string {
  const quote = connectorType === "clickhouse" ? "`" : '"';
  return `${quote}${name.replaceAll(quote, quote + quote)}${quote}`;
}

function defaultSchema(connector: ConnectorShape): string {
  return connector.type === "clickhouse" ? (connector.database ?? "default") : (connector.schema ?? "public");
}

/** DataFusion registers an upload under its lower-case name. */
const storedName = (name: string, connectorType: string): string =>
  connectorType === "local_file" ? name.toLowerCase() : name;

type TableName = Pick<DiscoveredTableDto, "schemaName" | "name">;

/**
 * The quoted table name, with its schema when the source needs it or when
 * another of `all` has the same name, because the guard checks every match.
 */
export function tableReference(table: TableName, connector: ConnectorShape, all: TableName[] = []): string {
  const name = quoteIdentifier(storedName(table.name, connector.type), connector.type);
  const ambiguous = all.some(
    (other) => other.schemaName !== table.schemaName && other.name.toLowerCase() === table.name.toLowerCase(),
  );
  return table.schemaName === defaultSchema(connector) && !ambiguous
    ? name
    : `${quoteIdentifier(table.schemaName, connector.type)}.${name}`;
}

export interface RunTarget {
  /** Exactly what is sent to the server: no surrounding space, no final `;`. */
  text: string;
  /** Offset of `text` in the editor, used to place error marks. */
  from: number;
  isSelection: boolean;
}

function trimmedAt(raw: string, from: number): { text: string; from: number } {
  const start = raw.length - raw.trimStart().length;
  return { text: raw.trim(), from: from + start };
}

/** The selection when there is one, otherwise the statement at the cursor. */
export function runTarget(
  doc: string,
  selectionFrom: number,
  selectionTo: number,
  dialect: SQLDialect,
): RunTarget | null {
  const selected = trimmedAt(doc.slice(selectionFrom, selectionTo), selectionFrom);
  if (selected.text !== "") {
    return { ...selected, isSelection: true };
  }
  // The tokenizer reads `*--` as one operator. The copy that is parsed gets a
  // digit there instead, so every offset stays the same.
  const parsed = doc.replace(/(?<!\/)[*+<>=~!@%^&|?](?=--|\/\*)/g, "1");
  const lineStart = doc.lastIndexOf("\n", selectionFrom - 1) + 1;
  const lineEnd = doc.indexOf("\n", selectionFrom);
  const line = doc.slice(lineStart, lineEnd < 0 ? doc.length : lineEnd).trim();
  const onComment = /^(--|\/\*|#)/.test(line);
  let found: { text: string; from: number; to: number } | null = null;
  for (let node = dialect.language.parser.parse(parsed).topNode.firstChild; node; node = node.nextSibling) {
    if (node.name !== "Statement") {
      continue;
    }
    const statement = { ...trimmedAt(doc.slice(node.from, node.to).replace(/;\s*$/, ""), node.from), to: node.to };
    if (statement.text === "") {
      continue;
    }
    if (found !== null && node.from > selectionFrom) {
      // A comment or the indent before a statement belongs to that statement.
      const startsHere = (lineEnd < 0 || node.from < lineEnd) && node.from >= lineStart;
      if (found.to <= lineStart && (onComment || startsHere)) {
        found = statement;
      }
      break;
    }
    found = statement;
  }
  return found === null ? null : { text: found.text, from: found.from, isSelection: false };
}

/**
 * Offset in `sent` of the position a parser message names
 * (`at Line: n, Column: m` from the parser, `(line n, col m)` from ClickHouse;
 * 1-based, column counted in characters).
 */
export function errorOffset(message: string, sent: string): number | null {
  const match = /(?:at Line: |\(line )(\d+), (?:Column: |col )(\d+)/.exec(message);
  if (match === null) {
    return null;
  }
  const lines = sent.split("\n");
  const line = Number(match[1]) - 1;
  const text = lines[line];
  if (text === undefined) {
    return null;
  }
  const before = lines.slice(0, line).reduce((sum, l) => sum + l.length + 1, 0);
  const column = Array.from(text).slice(0, Math.max(0, Number(match[2]) - 1)).join("").length;
  return before + column;
}

/**
 * CSV (RFC 4180) or tab-separated text. Text that a spreadsheet would read as a
 * formula gets a leading `'`; numbers are left alone (FR-11).
 */
export function toDelimited(
  columns: { name: string; arrowType: string }[],
  rows: unknown[][],
  delimiter: "," | "\t",
): string {
  const field = (value: unknown, numeric: boolean): string => {
    if (value === null || value === undefined) {
      return "";
    }
    let text = typeof value === "object" ? JSON.stringify(value) : String(value);
    if (typeof value === "string" && !numeric && /^[=+\-@\t\r]/.test(text)) {
      text = `'${text}`;
    }
    return text.includes(delimiter) || /["\r\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
  };
  const header = columns.map((c) => field(c.name, false));
  const body = rows.map((row) => row.map((v, i) => field(v, isNumericType(columns[i]?.arrowType ?? ""))));
  return [header, ...body].map((line) => line.join(delimiter)).join("\r\n") + "\r\n";
}

const collator = new Intl.Collator(undefined, { numeric: true });
const INTEGER = /^-?\d+$/;

/** Text that orders the way the values do. */
function sortText(value: unknown, isTime: boolean): string {
  if (typeof value === "object") {
    return JSON.stringify(value);
  }
  // `10:00:00` and `10:00:00.5` only compare when both have nine digits.
  return isTime
    ? String(value).replace(/(\d\d:\d\d:\d\d)(\.\d+)?/, (_, time: string, fraction = ".") => time + fraction.padEnd(10, "0"))
    : String(value);
}

function compare(x: unknown, y: unknown, numeric: boolean, isTime: boolean): number {
  if (!numeric) {
    return collator.compare(sortText(x, isTime), sortText(y, isTime));
  }
  // Integers beyond 2^53 arrive as text and must not pass through a double.
  if (INTEGER.test(String(x)) && INTEGER.test(String(y))) {
    const a = BigInt(String(x));
    const b = BigInt(String(y));
    return a < b ? -1 : a > b ? 1 : 0;
  }
  return Number(x) - Number(y);
}

/** A sorted copy of `rows` by one column; `NULL` always last (FR-10). */
export function sortRows(rows: unknown[][], column: number, arrowType: string, descending: boolean): unknown[][] {
  const numeric = isNumericType(arrowType);
  const isTime = /^Time/.test(arrowType);
  const direction = descending ? -1 : 1;
  return [...rows].sort((a, b) => {
    const x = a[column];
    const y = b[column];
    if (x === null || y === null) {
      return x === y ? 0 : x === null ? 1 : -1;
    }
    return direction * compare(x, y, numeric, isTime);
  });
}

/** Catalog of the tables this user may query, in the shape `lang-sql` expects. */
export function completionConfig(
  tables: DiscoveredTableDto[],
  connector: ConnectorShape,
  isAdmin: boolean,
) {
  const visible = tables.filter((t) => isAdmin || t.isQueryable);
  // `lang-sql` splits namespace keys on dots that are not escaped.
  const key = (name: string): string => name.replaceAll(".", "\\.");
  // Its own quoting skips reserved words and does not escape, so names are
  // always quoted here. shortcut: after a typed quote `lang-sql` uses the bare
  // label, so a name that contains that quote is not escaped there.
  const entry = (label: string, type: string, name = label) => ({
    label,
    type,
    apply: quoteIdentifier(name, connector.type),
  });
  type Level = ReturnType<typeof entry>;
  const schema: Record<string, { self: Level; children: Record<string, { self: Level; children: Level[] }> }> = {};
  for (const table of visible) {
    const level = (schema[key(table.schemaName)] ??= { self: entry(table.schemaName, "type"), children: {} });
    level.children[key(table.name)] = {
      self: entry(table.name, "type", storedName(table.name, connector.type)),
      children: table.columns.map((c) => entry(c.name, "property")),
    };
  }
  return {
    schema,
    defaultSchema: defaultSchema(connector),
    columns: columnSource(visible, connector.type),
  };
}

/** Column names without a `table.` prefix, which `lang-sql` does not offer. */
function columnSource(tables: DiscoveredTableDto[], connectorType: string): CompletionSource {
  const owners = new Map<string, string[]>();
  for (const table of tables) {
    for (const column of table.columns) {
      const names = owners.get(column.name);
      if (names === undefined) {
        owners.set(column.name, [table.name]);
      } else {
        names.push(table.name);
      }
    }
  }
  const options = [...owners].map(([label, names]) => ({
    label,
    type: "property",
    detail: names.length > 3 ? `${names.length} tables` : names.join(", "),
    apply: quoteIdentifier(label, connectorType),
  }));
  return (context) => {
    const word = context.matchBefore(/\w*/);
    if (word === null || (word.from === word.to && !context.explicit)) {
      return null;
    }
    const before = context.state.sliceDoc(Math.max(0, word.from - 1), word.from);
    const node = syntaxTree(context.state).resolveInner(context.pos, -1);
    if (/^[."`']$/.test(before) || /String|Comment/.test(node.name)) {
      return null;
    }
    return { from: word.from, options, validFor: /^\w*$/ };
  };
}

/** `line L, column C` of `offset`, counted in characters. */
export function positionLabel(doc: string, offset: number): string {
  const before = doc.slice(0, offset).split("\n");
  return `line ${before.length}, column ${Array.from(before[before.length - 1] ?? "").length + 1}`;
}
