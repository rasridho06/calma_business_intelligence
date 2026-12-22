// Defence-in-depth against stored XSS through `ChartDef.echartsOptions`
// (final fix wave C2). The server rejects `<`/`>` at commit time; the client
// additionally keeps ECharts' tooltip off its HTML renderer.

const HTML_CHARS = /[<>]/;

function safeTooltip(tip: unknown): unknown {
  if (tip === null || typeof tip !== "object" || Array.isArray(tip)) {
    return tip;
  }
  const { formatter, ...rest } = tip as Record<string, unknown>;
  const safe: Record<string, unknown> = { ...rest, renderMode: "richText" };
  if (
    formatter !== undefined &&
    !(typeof formatter === "string" && HTML_CHARS.test(formatter))
  ) {
    safe.formatter = formatter;
  }
  return safe;
}

/** Force `tooltip.renderMode: "richText"` and drop HTML-bearing formatter strings. */
export function withSafeTooltip<T extends Record<string, unknown>>(option: T): T {
  if (!("tooltip" in option)) {
    return option;
  }
  const tip = option.tooltip;
  return {
    ...option,
    tooltip: Array.isArray(tip) ? tip.map(safeTooltip) : safeTooltip(tip),
  };
}
