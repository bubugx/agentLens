import type {
  Session,
  Trajectory,
  TrajectoryEdge,
  TrajectoryKind,
  TrajectoryLoop,
  TrajectoryNode,
  TrajectorySummary,
} from "./types";
import { traceable } from "./trajectory";

// [id, parent, kind, name, agent label, start s, end s | null, status, input hash]
type Step = [
  string,
  string | null,
  TrajectoryKind,
  string,
  string,
  number,
  number | null,
  TrajectoryNode["status"]?,
  string?,
];

const claudeSteps = (): Step[] => [
  ["session", null, "session", "Session", "main", 0, null],
  ["turn-1", "session", "turn", "Turn 1", "main", 0, 96],
  ["t1", "turn-1", "tool", "Read", "main", 3, 4, "ok", "a1"],
  ["t2", "turn-1", "tool", "Grep", "main", 6, 7.2, "ok", "b2"],
  ["task", "turn-1", "agent", "Task", "Explore", 9, 52],
  ["s1", "task", "tool", "Glob", "Explore", 11, 11.6, "ok", "c3"],
  ["s2", "task", "mcp", "mcp__docs__search", "Explore", 13, 21.5, "ok", "d4"],
  ["s3", "task", "tool", "Read", "Explore", 24, 25, "ok", "e5"],
  ["s4", "task", "tool", "Read", "Explore", 27, 28.4, "ok", "f6"],
  ["t3", "turn-1", "tool", "Edit", "main", 56, 57, "ok", "g7"],
  ["t4", "turn-1", "tool", "Bash", "main", 60, 71, "error", "h8"],
  ["t5", "turn-1", "tool", "Bash", "main", 74, 84, "error", "h8"],
  ["t6", "turn-1", "tool", "Bash", "main", 86, 95, "ok", "h8"],
  ["turn-2", "session", "turn", "Turn 2", "main", 140, 188],
  ["t7", "turn-2", "tool", "Read", "main", 143, 144, "ok", "a1"],
  ["t8", "turn-2", "mcp", "mcp__github__create_pr", "main", 150, 166, "ok", "i9"],
  ["t9", "turn-2", "tool", "Bash", "main", 170, 186, "ok", "j0"],
];
const codexSteps = (): Step[] => [
  ["session", null, "session", "Session", "main", 0, null],
  ["turn-1", "session", "turn", "Turn 1", "main", 0, 74],
  ["c1", "turn-1", "tool", "exec", "main", 4, 5.5, "ok", "k1"],
  ["c2", "turn-1", "tool", "exec", "main", 8, 26, "ok", "k2"],
  ["c3", "turn-1", "mcp", "node_repl.js", "main", 30, 33, "error", "k3"],
  ["c4", "turn-1", "agent", "spawn_agent", "subagent", 36, 61],
  ["c5", "turn-1", "tool", "apply_patch", "main", 64, 66, "ok", "k4"],
  ["turn-2", "session", "turn", "Turn 2", "main", 110, 150],
  ["c6", "turn-2", "tool", "exec", "main", 113, 131, "ok", "k2"],
  ["c7", "turn-2", "tool", "wait", "main", 134, null, "unpaired", "k5"],
];

function build(session: Session, steps: Step[], offset: number): Trajectory {
  const base = (session.modified - 3600 - offset) * 1000;
  const nodes: TrajectoryNode[] = steps.map(
    ([id, parentId, kind, name, agentLabel, start, end, status = "ok", hash = ""], seq) => ({
      id,
      parentId,
      seq,
      kind,
      name,
      agentLabel,
      callId: ["tool", "mcp", "agent"].includes(kind) ? id : null,
      start: base + start * 1000,
      end: end === null ? null : base + end * 1000,
      duration: 0,
      inputLen: hash ? 40 + seq * 17 : 0,
      inputHash: hash,
      outputLen: hash ? 300 + seq * 211 : 0,
      status,
      looping: false,
    }),
  );
  const byId = new Map(nodes.map((n) => [n.id, n]));
  // Unpaired calls end at the next observed event, matching the native parser.
  nodes.forEach((n, i) => {
    if (n.end === null && n.kind !== "session") n.end = nodes[i + 1]?.start ?? n.start + 9000;
  });
  for (const n of [...nodes].reverse()) {
    const parent = n.parentId ? byId.get(n.parentId) : undefined;
    if (parent) parent.end = Math.max(parent.end ?? parent.start, n.end ?? n.start);
  }
  nodes.forEach((n) => (n.duration = Math.max(0, (n.end ?? n.start) - n.start)));
  const groups = new Map<string, TrajectoryNode[]>();
  for (const n of nodes.filter((n) => (n.kind === "tool" || n.kind === "mcp") && n.inputHash)) {
    const key = `${n.agentLabel}|${n.name}|${n.inputHash}`;
    groups.set(key, [...(groups.get(key) || []), n]);
  }
  const loops: TrajectoryLoop[] = [...groups.values()]
    .filter((g) => g.length >= 3)
    .map((g) => {
      g.forEach((n) => (n.looping = true));
      return {
        name: g[0].name,
        hash: g[0].inputHash,
        agentLabel: g[0].agentLabel,
        count: g.length,
        ids: g.map((n) => n.id),
      };
    });
  const edges: TrajectoryEdge[] = [];
  const last = new Map<string, TrajectoryNode>();
  for (const n of nodes) {
    const parent = n.parentId ? byId.get(n.parentId) : undefined;
    if (!parent) continue;
    edges.push({
      from: parent.id,
      to: n.id,
      kind: n.kind === "agent" ? "spawn" : "call",
      gap: n.start - parent.start,
    });
    const prev = last.get(parent.id);
    if (prev)
      edges.push({
        from: prev.id,
        to: n.id,
        kind: "next",
        gap: n.start - (prev.end ?? prev.start),
      });
    last.set(parent.id, n);
  }
  const calls = nodes.filter((n) => ["tool", "mcp", "agent"].includes(n.kind));
  const slowest = calls.reduce<TrajectoryNode | null>(
    (best, n) => (!best || n.duration > best.duration ? n : best),
    null,
  );
  const root = nodes[0];
  return {
    summary: {
      ...summaryFor(session),
      parsed: true,
      start: root.start,
      end: root.end ?? root.start,
      duration: root.duration,
      nodes: nodes.length,
      tools: calls.filter((n) => n.kind !== "agent").length,
      subagents: calls.filter((n) => n.kind === "agent").length,
      errors: calls.filter((n) => n.status === "error").length,
      loops: loops.length,
      slowestId: slowest?.id ?? null,
      slowestName: slowest?.name ?? "",
      slowestDuration: slowest?.duration ?? 0,
    },
    nodes,
    edges,
    loops,
  };
}

function summaryFor(session: Session): TrajectorySummary {
  return {
    sessionId: session.id,
    agent: session.agent,
    project: session.project,
    path: session.path,
    size: session.size,
    modified: session.modified,
    parsed: false,
    parentSessionId: null,
    start: 0,
    end: 0,
    duration: 0,
    nodes: 0,
    tools: 0,
    subagents: 0,
    errors: 0,
    loops: 0,
    slowestId: null,
    slowestName: "",
    slowestDuration: 0,
    truncated: false,
  };
}

const supported = (s: Session) => traceable(s);

export function demoTrajectory(sessions: Session[], id: string): Trajectory {
  const index = sessions.filter(supported).findIndex((s) => s.id === id);
  if (index < 0)
    throw new Error("Session not found or trajectories are not supported for this Agent");
  const session = sessions.filter(supported)[index];
  return build(
    session,
    session.agent === "claude" ? claudeSteps() : codexSteps(),
    (index % 3) * 600,
  );
}

/** The first two sessions per Agent behave as already parsed. */
export function demoTrajectories(sessions: Session[]): TrajectorySummary[] {
  return sessions
    .filter(supported)
    .map((s, i, all) =>
      all.slice(0, i).filter((x) => x.agent === s.agent).length < 2
        ? demoTrajectory(sessions, s.id).summary
        : summaryFor(s),
    );
}
