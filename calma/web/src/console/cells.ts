// Cell helpers shared by the console, BI Studio and charts. No imports, so that
// `App.tsx` does not pull the editor into the initial bundle.

/** True for numbers, also inside `Dictionary`, `LowCardinality` or `Nullable`. */
export const isNumericType = (arrowType: string): boolean =>
  /^(?:Dictionary\([^,]+, |LowCardinality\(|Nullable\()*(?:U?Int\d|Float\d|Decimal)/.test(arrowType);

export function formatCell(value: unknown): string {
  if (value === null || value === undefined) {
    return "NULL";
  }
  return typeof value === "object" ? JSON.stringify(value) : String(value);
}
