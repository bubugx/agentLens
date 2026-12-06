<script setup lang="ts">
import { computed, onScopeDispose, ref, shallowRef, watch } from "vue";
import {
  ChevronRight,
  LoaderCircle,
  Plug,
  RefreshCw,
  Server,
  Timer,
  TriangleAlert,
} from "lucide-vue-next";
import * as client from "../lib/client";
import { t } from "../lib/i18n";
import { AGENT_META, bytes } from "../lib/types";
import type { McpToolUsage, McpUsageReport, Snapshot } from "../lib/types";
import {
  errorRate,
  formatDuration,
  groupByServer,
  mcpTotals,
  MCP_AGENTS,
  MCP_RANGES,
  type McpRange,
} from "../lib/mcp";
import AgentIcon from "./AgentIcon.vue";
import Badge from "./Badge.vue";
import ContextHelp from "./ContextHelp.vue";
import EmptyState from "./EmptyState.vue";
import PageHeading from "./PageHeading.vue";
import UiSelect from "./UiSelect.vue";
import UiTabs from "./UiTabs.vue";

const props = defineProps<{ data: Snapshot; query: string }>();

const range = ref<McpRange>(7),
  agent = ref("all"),
  lastReport = shallowRef<{ days: McpRange; data: McpUsageReport }>(),
  loading = ref(true),
  error = ref("");
const sort = ref("calls"),
  attention = ref(false),
  details = ref(false),
  collapsed = ref(new Set<string>());
const report = computed(() =>
  lastReport.value?.days === range.value ? lastReport.value.data : null,
);
let refreshPending = false;
let disposed = false;
let inFlight = false;
const waitingForScan = computed(() => client.native && !props.data.scannedAt);

async function load() {
  if (waitingForScan.value) return;
  refreshPending = true;
  loading.value = true;
  error.value = "";
  if (inFlight) return;
  inFlight = true;
  while (refreshPending && !disposed) {
    refreshPending = false;
    const days = range.value;
    try {
      const data = await client.mcpUsage(days);
      if (!disposed && days === range.value) lastReport.value = { days, data };
    } catch (e) {
      if (!disposed && !refreshPending) error.value = e instanceof Error ? e.message : String(e);
    }
  }
  inFlight = false;
  loading.value = false;
}
watch([range, () => props.data.scannedAt], load, { immediate: true });
onScopeDispose(() => {
  disposed = true;
});

const agentName = (id: string) => AGENT_META[id]?.name || id;
const scopedTools = computed(() =>
  (report.value?.tools || []).filter(
    (u) =>
      (agent.value === "all" || u.agent === agent.value) &&
      `${u.server} ${u.tool} ${u.agent} ${agentName(u.agent)}`
        .toLowerCase()
        .includes(props.query.toLowerCase()),
  ),
);
const tools = computed(() =>
  scopedTools.value.filter((u) => !attention.value || u.errors > 0 || u.unpaired > 0),
);
const score = (u: McpToolUsage) =>
  sort.value === "latency"
    ? u.timedCalls
      ? u.p95Duration
      : -1
    : sort.value === "errors"
      ? u.calls > u.unpaired
        ? errorRate(u)
        : -1
      : u.calls;
const groups = computed(() =>
  groupByServer(tools.value)
    .map((g) => ({
      ...g,
      tools: [...g.tools].sort((a, b) => score(b) - score(a) || a.tool.localeCompare(b.tool)),
    }))
    .sort((a, b) =>
      sort.value === "calls" ? b.calls - a.calls : score(b.tools[0]) - score(a.tools[0]),
    ),
);
const totals = computed(() => mcpTotals(scopedTools.value));
const slowest = computed(() => totals.value.slowest);
const columns = computed(() => (details.value ? 9 : 6));
function toggle(key: string) {
  const next = new Set(collapsed.value);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  collapsed.value = next;
}
const percent = (value: number) => `${(value * 100).toFixed(value && value < 0.1 ? 1 : 0)}%`;
const rangeLabel = (days: number) => (days === 1 ? t("Last 24 hours") : t("Last {0} days", days));
</script>
<template>
  <PageHeading :title="t('MCP')">
    <ContextHelp :label="t('MCP data')">
      <p>
        {{
          t(
            "AgentLens computes MCP statistics locally and displays only aggregates. Session contents stay in the original transcripts.",
          )
        }}
      </p>
      <p>
        {{
          t(
            "Error rates use calls with a recorded result. Typical and peak durations use calls with recorded timing.",
          )
        }}
      </p>
    </ContextHelp>
    <UiSelect
      :model-value="range"
      :label="t('MCP time range')"
      :options="MCP_RANGES.map((d) => ({ value: d, label: rangeLabel(d) }))"
      @update:model-value="range = $event as McpRange"
    />
    <button
      class="button secondary"
      :disabled="loading"
      @click="load"
    >
      <RefreshCw
        :size="14"
        :class="{ spin: loading }"
      />
      {{ t("Refresh MCP data") }}
    </button>
  </PageHeading>
  <div class="resource-strip mcp-strip">
    <div>
      <span class="resource-icon"><Plug :size="20" /></span>
      <span>
        {{ t("MCP calls") }}
        <strong>{{ report ? totals.calls.toLocaleString() : "—" }}</strong>
      </span>
    </div>
    <div>
      <span class="resource-icon"><TriangleAlert :size="20" /></span>
      <span>
        {{ t("Error rate") }}
        <strong>
          {{ totals.calls > totals.unpaired ? percent(totals.errorRate) : "—" }}
          <small v-if="report">{{ t("{0} errors", totals.errors) }}</small>
        </strong>
      </span>
    </div>
    <div>
      <span class="resource-icon"><Server :size="20" /></span>
      <span>
        {{ t("MCP servers") }}
        <strong>
          {{ report ? totals.servers : "—" }}
          <small v-if="report">{{ t("{0} tools", totals.tools) }}</small>
        </strong>
      </span>
    </div>
    <div>
      <span class="resource-icon"><Timer :size="20" /></span>
      <span :title="slowest ? `${slowest.server}.${slowest.tool}` : undefined">
        {{ t("Slowest tool (P95)") }}
        <strong>
          {{ slowest ? formatDuration(slowest.p95Duration) : "—" }}
          <small v-if="slowest">{{ slowest.server }} · {{ slowest.tool }}</small>
        </strong>
      </span>
    </div>
  </div>
  <p class="mcp-coverage">
    {{ t("Recorded MCP calls only · Claude Code and Codex. Calls inside scripts may not appear.") }}
  </p>
  <div class="page-toolbar mcp-toolbar">
    <UiTabs
      v-model="agent"
      class="filter-tabs"
      :label="t('MCP Agents')"
      :options="[
        { value: 'all', label: t('All agents') },
        ...MCP_AGENTS.map((a) => ({ value: a, label: agentName(a) })),
      ]"
    />
    <div class="inline-controls">
      <button
        class="button secondary"
        :aria-pressed="attention"
        @click="attention = !attention"
      >
        <TriangleAlert :size="14" />
        {{ t("Errors & missing results") }}
      </button>
      <UiSelect
        v-model="sort"
        :label="t('Sort MCP tools')"
        :options="[
          { value: 'calls', label: t('Most calls') },
          { value: 'errors', label: t('Highest error rate') },
          { value: 'latency', label: t('Slowest P95') },
        ]"
      />
    </div>
  </div>
  <section
    class="panel"
    :aria-label="t('MCP tool usage')"
    :aria-busy="loading"
  >
    <div class="section-heading">
      <div>
        <h2>{{ t("MCP tool usage") }}</h2>
        <p v-if="report">
          {{ rangeLabel(range) }} · {{ t("{0} tools", tools.length) }}
          <template v-if="agent === 'all' && !query && !attention">
            ·
            {{
              t(
                "{0} of {1} read sessions used MCP in this range",
                report.sessionsWithMcp,
                report.sessions,
              )
            }}
          </template>
        </p>
      </div>
      <button
        class="text-button"
        :aria-pressed="details"
        @click="details = !details"
      >
        {{ details ? t("Hide extra metrics") : t("Show extra metrics") }}
      </button>
    </div>
    <p
      v-if="loading"
      class="panel-note"
      role="status"
    >
      <LoaderCircle
        class="spin"
        :size="16"
      />
      {{ waitingForScan ? t("Waiting for the session scan…") : t("Reading MCP calls…") }}
    </p>
    <p
      v-if="totals.unpaired"
      class="panel-note"
    >
      {{ t("{0} calls have no recorded result.", totals.unpaired) }}
    </p>
    <p
      v-if="report?.failedSessions || report?.partialSessions"
      class="panel-note"
      role="status"
    >
      {{
        t(
          "Session coverage is incomplete. {0} could not be read and {1} were read partially.",
          report.failedSessions,
          report.partialSessions,
        )
      }}
    </p>
    <div
      v-if="error"
      class="panel-note"
      role="alert"
    >
      {{ t(error) }}
    </div>
    <div
      v-if="groups.length"
      class="table-wrap"
    >
      <table class="mcp-table">
        <thead>
          <tr>
            <th>{{ t("Tool") }}</th>
            <th>{{ t("Calls") }}</th>
            <th>{{ t("Errors") }}</th>
            <th>{{ t("Average") }}</th>
            <th :title="t('95% of calls with recorded timing took this long or less.')">P95</th>
            <th v-if="details">{{ t("Max") }}</th>
            <th v-if="details">{{ t("Subagent calls") }}</th>
            <th v-if="details">{{ t("Avg result") }}</th>
            <th>{{ t("Sessions") }}</th>
          </tr>
        </thead>
        <tbody
          v-for="g in groups"
          :key="g.key"
        >
          <tr class="mcp-server-row">
            <td :colspan="columns">
              <button
                class="mcp-server-toggle"
                :aria-expanded="!collapsed.has(g.key)"
                :aria-label="t('Toggle server {0} for {1}', g.server, agentName(g.agent))"
                @click="toggle(g.key)"
              >
                <div class="inline-agent">
                  <ChevronRight
                    :size="14"
                    :class="{ 'mcp-expanded': !collapsed.has(g.key) }"
                  />
                  <AgentIcon
                    :id="g.agent"
                    small
                  />
                  <strong>{{ g.server }}</strong>
                  <span class="secondary">{{ agentName(g.agent) }}</span>
                  <span class="secondary">· {{ t("{0} calls", g.calls) }}</span>
                  <Badge
                    v-if="g.errors"
                    tone="red"
                  >
                    {{ t("{0} errors", g.errors) }}
                  </Badge>
                </div>
                <span
                  class="mcp-share"
                  aria-hidden="true"
                >
                  <i :style="{ width: `${totals.calls ? (g.calls / totals.calls) * 100 : 0}%` }" />
                </span>
              </button>
            </td>
          </tr>
          <tr
            v-for="u in collapsed.has(g.key) ? [] : g.tools"
            :key="u.tool"
            :data-tool="`${u.agent}:${u.server}.${u.tool}`"
          >
            <td>
              <span class="mcp-tool-name">{{ u.tool }}</span>
            </td>
            <td class="tabular">
              {{ u.calls.toLocaleString() }}
            </td>
            <td class="tabular">
              <Badge
                v-if="u.errors"
                :tone="errorRate(u) >= 0.1 ? 'red' : 'amber'"
              >
                {{ u.errors }} · {{ percent(errorRate(u)) }}
              </Badge>
              <span
                v-else
                class="secondary"
              >
                {{ u.calls > u.unpaired ? "0" : "—" }}
              </span>
              <small
                v-if="u.unpaired"
                class="secondary"
                :title="t('Calls without a recorded result')"
              >
                · {{ t("{0} no result", u.unpaired) }}
              </small>
            </td>
            <td class="tabular">
              {{ u.timedCalls ? formatDuration(u.avgDuration) : "—" }}
            </td>
            <td class="tabular">
              <span :class="{ 'mcp-slowest': slowest === u }">
                {{ u.timedCalls ? formatDuration(u.p95Duration) : "—" }}
              </span>
            </td>
            <td
              v-if="details"
              class="tabular"
            >
              {{ u.timedCalls ? formatDuration(u.maxDuration) : "—" }}
            </td>
            <td
              v-if="details"
              class="tabular"
            >
              {{ u.subagentCalls ? percent(u.subagentCalls / u.calls) : "—" }}
            </td>
            <td
              v-if="details"
              class="tabular"
            >
              {{ u.avgOutputLen === null ? "—" : bytes(u.avgOutputLen) }}
            </td>
            <td class="tabular">{{ u.sessions.toLocaleString() }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <EmptyState
      v-else-if="report && !loading && !error"
      :title="
        scopedTools.length || query || agent !== 'all'
          ? t('No matching MCP tools')
          : report.failedSessions || report.partialSessions
            ? t('No MCP calls found in readable data')
            : t('No MCP calls recorded')
      "
      :description="
        scopedTools.length || query || agent !== 'all'
          ? t('Try another Agent, search or error filter.')
          : report.failedSessions || report.partialSessions
            ? t('Refresh MCP data to retry reading the session transcripts.')
            : t(
                'No MCP tool calls were found in Claude Code or Codex sessions for this range. Other Agents are not supported yet.',
              )
      "
    >
      <template #icon><Plug :size="24" /></template>
    </EmptyState>
  </section>
</template>
