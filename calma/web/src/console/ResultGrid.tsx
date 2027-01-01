// Result table of the Query Console (Spec 04 FR-10, FR-11, EC-4, NFR-4, NFR-5).
import { memo, useMemo, useRef, useState } from "react";
import type { KeyboardEvent } from "react";

import type { QueryExecuteResponse } from "../api.ts";
import { formatCell } from "./cells.ts";
import { sortRows, toDelimited } from "./sqlText.ts";

const PAGE_SIZE = 100;

/** The Clipboard API exists only on HTTPS and localhost, so keep a fallback. */
async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const area = document.createElement("textarea");
    area.value = text;
    // A modal dialog makes the rest of the page inert, so the area must be inside it.
    (document.querySelector("dialog[open]") ?? document.body).append(area);
    area.select();
    const copied = document.execCommand("copy");
    area.remove();
    return copied;
  }
}

function downloadCsv(result: QueryExecuteResponse): void {
  const url = URL.createObjectURL(
    new Blob([toDelimited(result.columns, result.rows, ",")], { type: "text/csv;charset=utf-8" }),
  );
  const link = document.createElement("a");
  link.href = url;
  link.download = "calma-query.csv";
  link.click();
  URL.revokeObjectURL(url);
}

const button = "rounded-md border border-slate-300 bg-white px-2.5 py-1 font-medium text-slate-700 hover:bg-slate-50 disabled:opacity-50";

/** Give it a `key` per run, so page, sort and selection start over. */
export const ResultGrid = memo(function ResultGrid({ result }: { result: QueryExecuteResponse }): React.JSX.Element {
  const [sort, setSort] = useState<{ column: number; descending: boolean } | null>(null);
  const [page, setPage] = useState(0);
  const [cursor, setCursor] = useState({ row: 0, column: 0 });
  const [picked, setPicked] = useState<{ name: string; type: string; value: unknown } | null>(null);
  const [note, setNote] = useState("");
  const dialog = useRef<HTMLDialogElement>(null);

  const rows = useMemo(() => {
    const type = sort === null ? undefined : result.columns[sort.column]?.arrowType;
    return sort === null || type === undefined
      ? result.rows
      : sortRows(result.rows, sort.column, type, sort.descending);
  }, [result, sort]);

  const pages = Math.max(1, Math.ceil(rows.length / PAGE_SIZE));
  const first = page * PAGE_SIZE;
  const shown = rows.slice(first, first + PAGE_SIZE);

  function goTo(next: number): void {
    setPage(next);
    setCursor({ row: 0, column: 0 });
  }

  function toggleSort(column: number): void {
    setSort((current) =>
      current?.column !== column ? { column, descending: false } : current.descending ? null : { column, descending: true },
    );
    goTo(0);
  }

  function open(row: number, column: number): void {
    const info = result.columns[column];
    if (info !== undefined) {
      setNote("");
      setPicked({ name: info.name, type: info.arrowType, value: shown[row]?.[column] ?? null });
      dialog.current?.showModal();
    }
  }

  async function copy(text: string): Promise<void> {
    setNote((await copyText(text)) ? "Copied." : "Copying is blocked by the browser.");
  }

  // One cell is in the tab order; arrow keys move between cells (NFR-5).
  function onKeyDown(event: KeyboardEvent<HTMLTableSectionElement>): void {
    const step: Record<string, [number, number]> = {
      ArrowUp: [-1, 0],
      ArrowDown: [1, 0],
      ArrowLeft: [0, -1],
      ArrowRight: [0, 1],
    };
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      open(cursor.row, cursor.column);
      return;
    }
    const move = step[event.key];
    if (move === undefined) {
      return;
    }
    event.preventDefault();
    const row = Math.min(shown.length - 1, Math.max(0, cursor.row + move[0]));
    const column = Math.min(result.columns.length - 1, Math.max(0, cursor.column + move[1]));
    setCursor({ row, column });
    (event.currentTarget.rows[row]?.cells[column] as HTMLElement | undefined)?.focus();
  }

  return (
    <div className="flex flex-col gap-2 text-xs">
      <div className="flex flex-wrap items-center justify-end gap-2">
        <span role="status" className="text-slate-500">
          {note}
        </span>
        {sort !== null && result.truncated && <span className="text-amber-800">Sorted loaded rows only</span>}
        <button type="button" className={button} onClick={() => void copy(toDelimited(result.columns, rows, "\t"))}>
          Copy
        </button>
        <button type="button" className={button} onClick={() => downloadCsv({ ...result, rows })}>
          Download CSV
        </button>
      </div>

      <div className="max-h-96 overflow-auto rounded-md border border-slate-200">
        <table className="w-full border-collapse text-left">
          <caption className="sr-only">Query result. Press Enter on a cell to see its full value.</caption>
          <thead className="sticky top-0 bg-slate-50">
            <tr className="border-b border-slate-200">
              {result.columns.map((column, i) => (
                <th
                  key={i}
                  aria-sort={sort?.column !== i ? "none" : sort.descending ? "descending" : "ascending"}
                  className="px-3 py-2 font-semibold text-slate-800"
                >
                  <button type="button" onClick={() => toggleSort(i)} className="text-left">
                    {column.name}
                    {sort?.column === i && <span aria-hidden="true">{sort.descending ? " ▼" : " ▲"}</span>}
                    <span className="block font-mono text-[10px] font-normal text-slate-500">{column.arrowType}</span>
                  </button>
                </th>
              ))}
            </tr>
          </thead>
          <tbody onKeyDown={onKeyDown}>
            {shown.map((row, r) => (
              <tr key={first + r} className="border-b border-slate-100 last:border-0">
                {row.map((value, c) => (
                  <td
                    key={c}
                    tabIndex={cursor.row === r && cursor.column === c ? 0 : -1}
                    onClick={() => {
                      setCursor({ row: r, column: c });
                      open(r, c);
                    }}
                    className={`max-w-xs cursor-pointer truncate px-3 py-1.5 font-mono focus:outline-2 focus:outline-indigo-600 ${
                      value === null ? "italic text-slate-500" : "text-slate-800"
                    }`}
                  >
                    {formatCell(value)}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {rows.length > 0 && (
        <div className="flex items-center justify-between gap-2 text-slate-600">
          <span>
            Rows {(first + 1).toLocaleString("en-US")}–{(first + shown.length).toLocaleString("en-US")} of {rows.length.toLocaleString("en-US")}
          </span>
          <span className="flex gap-2">
            <button type="button" className={button} disabled={page === 0} onClick={() => goTo(page - 1)}>
              Previous page
            </button>
            <button type="button" className={button} disabled={page >= pages - 1} onClick={() => goTo(page + 1)}>
              Next page
            </button>
          </span>
        </div>
      )}

      <dialog ref={dialog} aria-label="Cell value" className="m-auto w-[32rem] max-w-full rounded-lg p-4 shadow-xl backdrop:bg-slate-900/40">
        {picked !== null && (
          <div className="flex flex-col gap-3">
            <div className="font-semibold text-slate-900">
              {picked.name} <span className="font-mono font-normal text-slate-500">{picked.type}</span>
            </div>
            <pre className="max-h-64 overflow-auto whitespace-pre-wrap break-all rounded bg-slate-50 p-2 font-mono text-slate-800">
              {formatCell(picked.value)}
            </pre>
            <div className="flex items-center justify-end gap-2">
              <span role="status" className="text-slate-500">
                {note}
              </span>
              <button type="button" className={button} onClick={() => void copy(picked.value === null ? "" : formatCell(picked.value))}>
                Copy value
              </button>
              <button type="button" className={button} onClick={() => dialog.current?.close()}>
                Close
              </button>
            </div>
          </div>
        )}
      </dialog>
    </div>
  );
});
