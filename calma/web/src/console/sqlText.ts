// Pure SQL text helpers of the Query Console (Spec 04 FR-2 to FR-5, FR-8, FR-11).
import { syntaxTree } from "@codemirror/language";
import type { CompletionSource } from "@codemirror/autocomplete";
import { PostgreSQL, SQLDialect, StandardSQL } from "@codemirror/lang-sql";

import type { DiscoveredTableDto } from "../api.ts";

export interface ConnectorShape {
  type: string;
  database: string | null;
  schema: string | null;
}

// `StandardSQL.spec` is empty, so the base keyword list comes from PostgreSQL.
const CLICKHOUSE = SQLDialect.define({
  ...StandardSQL.spec,
  backslashEscapes: true,
  identifierQuotes: '`"',
  keywords: `${PostgreSQL.spec.keywords} prewhere final sample settings format global array engine`,
  types: `${PostgreSQL.spec.types} string uint8 uint16 uint32 uint64 int8 int16 int32 int64 float32 float64 datetime64 lowcardinality nullable`,
});
const DATAFUSION = SQLDialect.define({
  ...StandardSQL.spec,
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

/** The quoted table name, with its schema only when the source needs it. */
export function tableReference(
  table: Pick<DiscoveredTableDto, "schemaName" | "name">,
  connector: ConnectorShape,
): string {
  const name = quoteIdentifier(table.name, connector.type);
  return table.schemaName === defaultSchema(connector)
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
  let found: { text: string; from: number } | null = null;
  for (let node = dialect.language.parser.parse(doc).topNode.firstChild; node; node = node.nextSibling) {
    if (node.name !== "Statement") {
      continue;
    }
    if (found !== null && node.from > selectionFrom) {
      break;
    }
    const statement = trimmedAt(doc.slice(node.from, node.to).replace(/;\s*$/, ""), node.from);
    if (statement.text !== "") {
      found = statement;
    }
  }
  return found === null ? null : { ...found, isSelection: false };
}

/**
 * Offset in `sent` of the position a parser message names
 * (`at Line: n, Column: m`, 1-based, column counted in characters).
 */
export function errorOffset(message: string, sent: string): number | null {
  const match = /at Line: (\d+), Column: (\d+)/.exec(message);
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

export const isNumericType = (arrowType: string): boolean => /^(U?Int\d|Float\d|Decimal)/.test(arrowType);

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

/** A sorted copy of `rows` by one column; `NULL` always last (FR-10). */
export function sortRows(rows: unknown[][], column: number, arrowType: string, descending: boolean): unknown[][] {
  const numeric = isNumericType(arrowType);
  const direction = descending ? -1 : 1;
  return [...rows].sort((a, b) => {
    const x = a[column];
    const y = b[column];
    if (x === null || y === null) {
      return x === y ? 0 : x === null ? 1 : -1;
    }
    return direction * (numeric ? Number(x) - Number(y) : collator.compare(String(x), String(y)));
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
  const schema: Record<string, Record<string, string[]>> = {};
  for (const table of visible) {
    (schema[key(table.schemaName)] ??= {})[key(table.name)] = table.columns.map((c) => c.name);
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
    ...(/^[a-z_][a-z0-9_]*$/.test(label) ? {} : { apply: quoteIdentifier(label, connectorType) }),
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
