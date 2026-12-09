import { describe, expect, it } from "vitest";
import { demoSnapshot } from "./demo";
import { demoTrajectories, demoTrajectory } from "./demo-trajectory";
import {
  ancestors,
  barGeometry,
  flattenTrajectory,
  formatDuration,
  hopGaps,
  loopCounts,
  timelineRange,
  traceable,
} from "./trajectory";

const sessions = demoSnapshot().sessions;
const claude = demoTrajectory(sessions, sessions.find((s) => s.agent === "claude")!.id);

describe("trajectory helpers", () => {
  it("flattens the call tree depth-first and hides collapsed subtrees", () => {
    const rows = flattenTrajectory(claude);
    expect(rows.map((r) => r.node.id).slice(0, 6)).toEqual([
      "session",
      "turn-1",
      "t1",
      "t2",
      "task",
      "s1",
    ]);
    expect(rows.find((r) => r.node.id === "s2")!.depth).toBe(3);
    expect(rows.find((r) => r.node.id === "task")!.children).toBe(4);
    const collapsed = flattenTrajectory(claude, new Set(["task"]));
    expect(collapsed.some((r) => r.node.id === "s1")).toBe(false);
    expect(collapsed).toHaveLength(rows.length - 4);
  });
  it("places gantt bars within the session span", () => {
    const range = timelineRange(claude);
    expect(range.span).toBe(claude.summary.duration);
    const root = barGeometry(claude.nodes[0], range);
    expect(root).toEqual({ left: 0, width: 100 });
    const tick = barGeometry({ ...claude.nodes[2], duration: 0 }, range);
    expect(tick.width).toBeGreaterThan(0);
  });
  it("formats durations across units", () => {
    expect(formatDuration(0)).toBe("0 ms");
    expect(formatDuration(420)).toBe("420 ms");
    expect(formatDuration(2400)).toBe("2.4 s");
    expect(formatDuration(192_000)).toBe("3 m 12 s");
    expect(formatDuration(3_840_000)).toBe("1 h 4 m");
  });
  it("exposes loops, hop gaps and ancestors", () => {
    expect(claude.loops).toHaveLength(1);
    expect(claude.loops[0]).toMatchObject({ name: "Bash", count: 3 });
    expect(loopCounts(claude).get("t5")).toBe(3);
    expect(hopGaps(claude).get("t2")).toBe(2000);
    expect(ancestors(claude, "s2")).toEqual(["task", "turn-1", "session"]);
    expect(claude.summary.slowestId).toBe("task");
    expect(claude.summary).toMatchObject({ subagents: 1, errors: 2, loops: 1 });
  });
  it("treats index and history files as non-transcripts", () => {
    expect(traceable({ agent: "codex", path: "/h/.codex/sessions/2026/rollout-1.jsonl" })).toBe(
      true,
    );
    expect(traceable({ agent: "codex", path: "/h/.codex/session_index.jsonl" })).toBe(false);
    expect(traceable({ agent: "claude", path: "C:\\h\\.claude\\projects\\p\\a.jsonl" })).toBe(true);
    expect(traceable({ agent: "claude", path: "/h/.claude/projects/p/agent-1.jsonl" })).toBe(false);
    expect(traceable({ agent: "gemini", path: "/h/.gemini/sessions/rollout-1.jsonl" })).toBe(false);
  });
  it("lists only supported sessions and keeps preview data content-free", () => {
    const list = demoTrajectories(sessions);
    expect(list.every((s) => ["claude", "codex"].includes(s.agent))).toBe(true);
    expect(list.some((s) => !s.parsed)).toBe(true);
    expect(() => demoTrajectory(sessions, "missing")).toThrow();
    const codex = demoTrajectory(sessions, list.find((s) => s.agent === "codex")!.sessionId);
    expect(codex.nodes.find((n) => n.id === "c7")!.status).toBe("unpaired");
    expect(codex.nodes.find((n) => n.kind === "mcp")!.status).toBe("error");
  });
});
