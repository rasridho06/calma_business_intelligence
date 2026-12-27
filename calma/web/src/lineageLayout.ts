/** The column of every node: one more than its last predecessor. Cycles end. */
export function lineageColumns(
  nodeIds: string[],
  edges: { sourceNodeId: string; targetNodeId: string }[],
): Map<string, number> {
  const columns = new Map(nodeIds.map((id) => [id, 0]));
  const waiting = new Map(nodeIds.map((id) => [id, 0]));
  const next = new Map<string, string[]>();
  for (const { sourceNodeId, targetNodeId } of edges) {
    if (sourceNodeId === targetNodeId) {
      continue;
    }
    next.set(sourceNodeId, [...(next.get(sourceNodeId) ?? []), targetNodeId]);
    waiting.set(targetNodeId, (waiting.get(targetNodeId) ?? 0) + 1);
  }
  const placed = new Set<string>();
  const ready = nodeIds.filter((id) => waiting.get(id) === 0);
  while (placed.size < nodeIds.length) {
    // Only cycles are left when nothing is ready: open one at its first node.
    const id = ready.shift() ?? nodeIds.find((candidate) => !placed.has(candidate));
    if (id === undefined) {
      break;
    }
    if (placed.has(id)) {
      continue;
    }
    placed.add(id);
    for (const target of next.get(id) ?? []) {
      if (placed.has(target)) {
        continue;
      }
      columns.set(target, Math.max(columns.get(target) ?? 0, (columns.get(id) ?? 0) + 1));
      const left = (waiting.get(target) ?? 0) - 1;
      waiting.set(target, left);
      if (left === 0) {
        ready.push(target);
      }
    }
  }
  return columns;
}
