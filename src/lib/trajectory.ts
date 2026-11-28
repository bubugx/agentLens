import type { Session, Trajectory, TrajectoryNode } from "./types";

/** Mirrors the native rule: only conversation transcripts, never index or history files. */
export function traceable(session: Pick<Session, "agent" | "path">): boolean {
  const parts = session.path.split(/[\\/]/);
  const name = parts.at(-1) || "";
  if (!name.endsWith(".jsonl")) return false;
  if (session.agent === "codex")
    return (
      name.startsWith("rollout-") &&
      (parts.includes("sessions") || parts.includes("archived_sessions"))
    );
  if (session.agent === "claude")
    return parts.includes("projects") && !name.startsWith("agent-") && !parts.includes("subagents");
  return false;
}

export interface TrajectoryRow {
  node: TrajectoryNode;
  depth: number;
  children: number;
}

/** Depth-first rows in event order; collapsed subtrees are hidden. */
export function flattenTrajectory(
  trajectory: Trajectory,
  collapsed: ReadonlySet<string> = new Set(),
): TrajectoryRow[] {
  const ids = new Set(trajectory.nodes.map((n) => n.id));
  const children = new Map<string | null, TrajectoryNode[]>();
  for (const node of [...trajectory.nodes].sort((a, b) => a.seq - b.seq)) {
    const parent = node.parentId && ids.has(node.parentId) ? node.parentId : null;
    children.set(parent, [...(children.get(parent) || []), node]);
  }
  const rows: TrajectoryRow[] = [];
  const visit = (node: TrajectoryNode, depth: number) => {
    const kids = children.get(node.id) || [];
    rows.push({ node, depth, children: kids.length });
    if (!collapsed.has(node.id)) kids.forEach((kid) => visit(kid, depth + 1));
  };
  (children.get(null) || []).forEach((root) => visit(root, 0));
  return rows;
}

export interface TimelineRange {
  start: number;
  span: number;
}
export function timelineRange(trajectory: Trajectory): TimelineRange {
  const starts = trajectory.nodes.map((n) => n.start).filter((s) => s > 0);
  if (!starts.length) return { start: 0, span: 1 };
  const start = Math.min(...starts);
  const end = Math.max(...trajectory.nodes.map((n) => n.end ?? n.start));
  return { start, span: Math.max(1, end - start) };
}

/** Gantt bar geometry in percent; zero-length events still get a visible tick. */
export function barGeometry(node: TrajectoryNode, range: TimelineRange) {
  const left = Math.min(100, Math.max(0, ((node.start - range.start) / range.span) * 100));
  const width = Math.min(100 - left, Math.max(0.4, (node.duration / range.span) * 100));
  return { left, width };
}

export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "0 ms";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(seconds < 10 ? 1 : 0)} s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} m ${Math.round(seconds % 60)} s`;
  const hours = Math.floor(minutes / 60);
  return `${hours} h ${minutes % 60} m`;
}

/** Hop gaps (previous sibling end → next start) keyed by the later node. */
export function hopGaps(trajectory: Trajectory): Map<string, number> {
  return new Map(trajectory.edges.filter((e) => e.kind === "next").map((e) => [e.to, e.gap]));
}

/** Loop occurrences keyed by node id. */
export function loopCounts(trajectory: Trajectory): Map<string, number> {
  const counts = new Map<string, number>();
  for (const loop of trajectory.loops) for (const id of loop.ids) counts.set(id, loop.count);
  return counts;
}

/** Ancestors to expand so a node becomes visible. */
export function ancestors(trajectory: Trajectory, id: string): string[] {
  const parents = new Map(trajectory.nodes.map((n) => [n.id, n.parentId]));
  const out: string[] = [];
  for (let p = parents.get(id); p && !out.includes(p); p = parents.get(p)) out.push(p);
  return out;
}
