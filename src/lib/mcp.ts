import type { McpToolUsage, McpUsageReport, Session } from "./types";

export const MCP_RANGES = [1, 7, 30] as const;
export type McpRange = (typeof MCP_RANGES)[number];

/** Agents whose session transcripts are scanned for MCP calls. */
export const MCP_AGENTS = ["claude", "codex"];

export const errorRate = (u: Pick<McpToolUsage, "calls" | "errors" | "unpaired">) => {
  const completed = u.calls - u.unpaired;
  return completed > 0 ? u.errors / completed : 0;
};

export interface McpServerGroup {
  key: string;
  agent: string;
  server: string;
  calls: number;
  errors: number;
  tools: McpToolUsage[];
}

/** Tools grouped per Agent and server, busiest first. */
export function groupByServer(tools: McpToolUsage[]): McpServerGroup[] {
  const groups = new Map<string, McpServerGroup>();
  for (const t of tools) {
    const key = `${t.agent}\u0000${t.server}`;
    const g = groups.get(key) || {
      key,
      agent: t.agent,
      server: t.server,
      calls: 0,
      errors: 0,
      tools: [],
    };
    g.calls += t.calls;
    g.errors += t.errors;
    g.tools.push(t);
    groups.set(key, g);
  }
  return [...groups.values()]
    .map((g) => ({ ...g, tools: [...g.tools].sort((a, b) => b.calls - a.calls) }))
    .sort(
      (a, b) =>
        b.calls - a.calls || a.agent.localeCompare(b.agent) || a.server.localeCompare(b.server),
    );
}

export function mcpTotals(tools: McpToolUsage[]) {
  const calls = tools.reduce((s, t) => s + t.calls, 0);
  const errors = tools.reduce((s, t) => s + t.errors, 0);
  const unpaired = tools.reduce((s, t) => s + t.unpaired, 0);
  const slowest = tools.reduce<McpToolUsage | null>(
    (best, t) => (t.timedCalls && (!best || t.p95Duration > best.p95Duration) ? t : best),
    null,
  );
  return {
    calls,
    errors,
    unpaired,
    errorRate: errorRate({ calls, errors, unpaired }),
    servers: new Set(tools.map((t) => `${t.agent}\u0000${t.server}`)).size,
    tools: tools.length,
    slowest,
  };
}

// [server, tool, calls per day, error ratio, avg ms, p95 ms, subagent share]
type Template = [string, string, number, number, number, number, number];
const TEMPLATES: Record<string, Template[]> = {
  claude: [
    ["github", "search_code", 9, 0.02, 820, 1900, 0.4],
    ["github", "create_pull_request", 1, 0, 2400, 3100, 0],
    ["docs", "search", 6, 0, 640, 1200, 0.6],
    ["playwright", "browser_navigate", 3, 0.18, 3800, 9600, 0],
  ],
  codex: [
    ["node_repl", "js", 4, 0.12, 1500, 4200, 0],
    ["docs", "search", 2, 0, 700, 1100, 0.5],
  ],
};

/** Preview data shaped like the native report; only Agents with observed sessions appear. */
export function demoMcpUsage(sessions: Session[], days: McpRange): McpUsageReport {
  const now = Date.now();
  const since = Math.floor(now / 1000) - days * 86400;
  const scale = { 1: 1, 7: 5, 30: 16 }[days];
  const supported = sessions.filter((s) => MCP_AGENTS.includes(s.agent));
  const tools: McpToolUsage[] = [];
  let sessionsWithMcp = 0;
  for (const [agent, templates] of Object.entries(TEMPLATES)) {
    const own = supported.filter((s) => s.agent === agent);
    if (!own.length) continue;
    let activeSessions = 0;
    templates.forEach(([server, tool, perDay, ratio, avg, p95, share], i) => {
      const calls = perDay * scale;
      const sessions = Math.min(own.length, Math.max(1, Math.ceil(calls / 4)));
      activeSessions = Math.max(activeSessions, sessions);
      tools.push({
        agent,
        server,
        tool,
        calls,
        errors: Math.round(calls * ratio),
        unpaired: 0,
        subagentCalls: Math.round(calls * share),
        sessions,
        timedCalls: calls,
        avgDuration: avg,
        p95Duration: p95,
        maxDuration: Math.round(p95 * 1.4),
        avgInputLen: 120 + i * 40,
        avgOutputLen: 1800 + i * 900,
      });
    });
    sessionsWithMcp += activeSessions;
  }
  tools.sort((a, b) => b.calls - a.calls || a.agent.localeCompare(b.agent));
  return {
    since,
    sessions: supported.length,
    failedSessions: 0,
    partialSessions: 0,
    sessionsWithMcp,
    calls: tools.reduce((s, t) => s + t.calls, 0),
    tools,
  };
}

export function formatDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "0 ms";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(seconds < 10 ? 1 : 0)} s`;
  const minutes = Math.floor(seconds / 60);
  return minutes < 60
    ? `${minutes} m ${Math.round(seconds % 60)} s`
    : `${Math.floor(minutes / 60)} h ${minutes % 60} m`;
}
