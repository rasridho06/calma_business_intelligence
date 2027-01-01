// Schema browser of the Query Console (Spec 04 FR-2, FR-3, EC-2, NFR-7).
import { memo, useState } from "react";

import type { DiscoveredTableDto } from "../api.ts";
import { quoteIdentifier, tableReference } from "./sqlText.ts";
import type { ConnectorShape } from "./sqlText.ts";

/** Tables start collapsed above this many columns, so large catalogs open fast. */
const EXPAND_ALL_BELOW = 60;

export const SchemaBrowser = memo(function SchemaBrowser({
  tables,
  connector,
  isAdmin,
  onInsert,
}: {
  tables: DiscoveredTableDto[];
  connector: ConnectorShape;
  isAdmin: boolean;
  onInsert: (text: string) => void;
}): React.JSX.Element {
  const [search, setSearch] = useState("");
  const [toggled, setToggled] = useState<Record<string, boolean>>({});
  const needle = search.trim().toLowerCase();
  const openByDefault = tables.reduce((sum, t) => sum + t.columns.length, 0) < EXPAND_ALL_BELOW;

  const shown = tables
    .map((table) => {
      const nameMatches = table.name.toLowerCase().includes(needle);
      const columns = nameMatches ? table.columns : table.columns.filter((c) => c.name.toLowerCase().includes(needle));
      return { table, columns, visible: nameMatches || columns.length > 0 };
    })
    .filter((entry) => entry.visible);
  const schemas = [...new Set(shown.map((entry) => entry.table.schemaName))];

  return (
    <aside aria-label="Schema" className="flex w-full flex-col gap-2 text-xs md:w-60 md:shrink-0">
      <div className="flex items-center justify-between">
        <h3 className="text-sm font-semibold text-slate-900">Schema</h3>
        <span className="text-slate-500">{tables.length} table(s)</span>
      </div>
      {tables.length === 0 ? (
        <p className="text-slate-500">No tables discovered yet. Run “Test &amp; discover” on the Connectors tab.</p>
      ) : (
        <>
          <input
            type="search"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            aria-label="Search tables and columns"
            placeholder="Search tables and columns…"
            className="rounded-md border border-slate-300 px-2.5 py-1.5 text-slate-900"
          />
          <div className="max-h-[32rem] overflow-auto">
            {shown.length === 0 && <p className="text-slate-500">Nothing matches.</p>}
            {schemas.map((schema) => (
              <div key={schema}>
                <div className="px-1 pt-1 text-slate-500">{schema}</div>
                <ul>
                  {shown
                    .filter((entry) => entry.table.schemaName === schema)
                    .map(({ table, columns }) => {
                      const blocked = !table.isQueryable && !isAdmin;
                      const open = !blocked && (needle !== "" || (toggled[table.id] ?? openByDefault));
                      return (
                        <li key={table.id}>
                          {blocked ? (
                            <div className="flex justify-between gap-2 px-1 py-0.5 text-slate-500">
                              <span className="truncate">🔒 {table.name}</span>
                              <span>not available</span>
                            </div>
                          ) : (
                            <div className="flex items-center gap-1">
                              <button
                                type="button"
                                aria-expanded={open}
                                aria-label={`Columns of ${table.name}`}
                                disabled={needle !== ""} // A search shows its matches open.
                                onClick={() => setToggled((t) => ({ ...t, [table.id]: !open }))}
                                className="w-4 text-slate-500"
                              >
                                {open ? "▾" : "▸"}
                              </button>
                              <button
                                type="button"
                                title="Insert into the editor"
                                onClick={() => onInsert(tableReference(table, connector, tables))}
                                className="min-w-0 flex-1 truncate rounded px-1 py-0.5 text-left font-semibold text-slate-800 hover:bg-indigo-50"
                              >
                                {table.name}
                              </button>
                              {table.rowCount !== null && (
                                <span className="text-slate-500">{table.rowCount.toLocaleString("en-US")} rows</span>
                              )}
                            </div>
                          )}
                          {open && (
                            <ul className="pl-5">
                              {columns.map((column) => (
                                <li key={column.name}>
                                  <button
                                    type="button"
                                    title="Insert into the editor"
                                    onClick={() => onInsert(quoteIdentifier(column.name, connector.type))}
                                    className="flex w-full justify-between gap-2 rounded px-1 py-0.5 text-left font-mono hover:bg-indigo-50"
                                  >
                                    <span className="truncate text-slate-800">
                                      {column.name}
                                      {column.isPrimaryKey && <span className="ml-1 text-amber-700">PK</span>}
                                    </span>
                                    <span className="text-slate-500">{column.dataType}</span>
                                  </button>
                                </li>
                              ))}
                            </ul>
                          )}
                        </li>
                      );
                    })}
                </ul>
              </div>
            ))}
          </div>
        </>
      )}
    </aside>
  );
});
