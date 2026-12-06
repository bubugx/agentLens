import { describe, expect, it } from "vitest";
import { demoSnapshot } from "./demo";
import { demoMcpUsage, errorRate, formatDuration, groupByServer, mcpTotals } from "./mcp";
import type { McpToolUsage } from "./types";

const usage = (agent: string, server: string, tool: string, calls: number, errors = 0, p95 = 100) =>
  ({
    agent,
    server,
    tool,
    calls,
    errors,
    unpaired: 0,
    subagentCalls: 0,
    sessions: 1,
    timedCalls: calls,
    avgDuration: p95 / 2,
    p95Duration: p95,
    maxDuration: p95,
    avgInputLen: 0,
    avgOutputLen: 0,
  }) satisfies McpToolUsage;

describe("mcp helpers", () => {
  const tools = [
    usage("claude", "github", "search", 5, 1, 900),
    usage("claude", "docs", "search", 9),
    usage("claude", "github", "create_pr", 6, 0, 3000),
    usage("codex", "github", "search", 2, 2),
  ];

  it("groups tools per Agent and server, busiest first", () => {
    const groups = groupByServer(tools);
    expect(groups.map((g) => [g.agent, g.server, g.calls, g.errors])).toEqual([
      ["claude", "github", 11, 1],
      ["claude", "docs", 9, 0],
      ["codex", "github", 2, 2],
    ]);
    expect(groups[0].tools.map((t) => t.tool)).toEqual(["create_pr", "search"]);
  });

  it("totals calls, errors, servers and the slowest tool", () => {
    const totals = mcpTotals(tools);
    expect(totals).toMatchObject({ calls: 22, errors: 3, servers: 3, tools: 4 });
    expect(totals.errorRate).toBeCloseTo(3 / 22);
    expect(totals.slowest?.tool).toBe("create_pr");
    expect(mcpTotals([])).toMatchObject({ calls: 0, errorRate: 0, slowest: null });
    expect(errorRate({ calls: 0, errors: 0, unpaired: 0 })).toBe(0);
  });

  it("formats durations", () => {
    expect(formatDuration(0)).toBe("0 ms");
    expect(formatDuration(640)).toBe("640 ms");
    expect(formatDuration(3800)).toBe("3.8 s");
    expect(formatDuration(125_000)).toBe("2 m 5 s");
  });

  it("keeps missing outcomes out of the error denominator and untimed calls out of P95", () => {
    const missing = { ...usage("codex", "docs", "search", 5), unpaired: 5, timedCalls: 0 };
    const failed = { ...usage("codex", "docs", "fetch", 4, 1), unpaired: 2, timedCalls: 0 };
    expect(mcpTotals([missing, failed])).toMatchObject({
      calls: 9,
      unpaired: 7,
      errorRate: 0.5,
      slowest: null,
    });
  });

  it("preview data only covers supported Agents and scales with the range", () => {
    const sessions = demoSnapshot().sessions;
    const day = demoMcpUsage(sessions, 1);
    const month = demoMcpUsage(sessions, 30);
    expect(new Set(day.tools.map((t) => t.agent))).toEqual(
      new Set(sessions.map((s) => s.agent).filter((a) => ["claude", "codex"].includes(a))),
    );
    expect(month.calls).toBeGreaterThan(day.calls);
    expect(day.calls).toBe(day.tools.reduce((s, t) => s + t.calls, 0));
  });
});
