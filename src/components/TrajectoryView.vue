<script setup lang="ts">
import { computed, onMounted, onScopeDispose, ref, shallowRef, watch } from "vue";
import {
  ArrowUpRight,
  Bot,
  ChevronDown,
  ChevronRight,
  LoaderCircle,
  MessageSquare,
  Plug,
  Repeat,
  Terminal,
  Timer,
  TriangleAlert,
  Workflow,
  Wrench,
} from "lucide-vue-next";
import * as client from "../lib/client";
import { t, locale } from "../lib/i18n";
import { AGENT_META, bytes, relativeTime } from "../lib/types";
import type { Snapshot, Trajectory, TrajectoryNode, TrajectorySummary } from "../lib/types";
import {
  ancestors,
  barGeometry,
  flattenTrajectory,
  formatDuration,
  hopGaps,
  loopCounts,
  timelineRange,
} from "../lib/trajectory";
import AgentIcon from "./AgentIcon.vue";
import Badge from "./Badge.vue";
import ContextHelp from "./ContextHelp.vue";
import EmptyState from "./EmptyState.vue";
import PageHeading from "./PageHeading.vue";

const props = defineProps<{ data: Snapshot; query: string; initial?: string | null }>();
const emit = defineEmits<{ reveal: [path: string] }>();

const PAGE = 300;
const list = ref<TrajectorySummary[]>([]),
  listLoading = ref(true),
  selected = ref<string | null>(props.initial || null),
  trajectory = shallowRef<Trajectory | null>(null),
  loading = ref(false),
  error = ref(""),
  collapsed = ref(new Set<string>()),
  limit = ref(PAGE),
  focused = ref<string | null>(null);
let request = 0;
let listRequest = 0;
let disposed = false;

const sessions = computed(() =>
  list.value.filter((s) =>
    `${s.sessionId} ${s.project} ${s.agent}`.toLowerCase().includes(props.query.toLowerCase()),
  ),
);
const current = computed(
  () => trajectory.value?.summary || list.value.find((s) => s.sessionId === selected.value),
);
const rows = computed(() =>
  trajectory.value ? flattenTrajectory(trajectory.value, collapsed.value) : [],
);
const range = computed(() =>
  trajectory.value ? timelineRange(trajectory.value) : { start: 0, span: 1 },
);
const loops = computed(() => (trajectory.value ? loopCounts(trajectory.value) : new Map()));
const gaps = computed(() => (trajectory.value ? hopGaps(trajectory.value) : new Map()));
const ticks = computed(() => [0, 0.25, 0.5, 0.75, 1].map((f) => f * range.value.span));

async function loadList() {
  const token = ++listRequest;
  listLoading.value = true;
  try {
    const result = await client.listTrajectories();
    if (disposed || token !== listRequest) return;
    list.value = result;
    if (!selected.value || !list.value.some((s) => s.sessionId === selected.value)) {
      selected.value = list.value[0]?.sessionId ?? null;
    } else {
      // Subagent files can change while the main transcript keeps the same metadata.
      await load(selected.value);
    }
  } catch (e) {
    if (!disposed && token === listRequest)
      error.value = t(e instanceof Error ? e.message : String(e));
  } finally {
    if (!disposed && token === listRequest) listLoading.value = false;
  }
}
async function load(id: string | null) {
  const token = ++request;
  trajectory.value = null;
  error.value = "";
  collapsed.value = new Set();
  limit.value = PAGE;
  focused.value = null;
  if (!id) {
    loading.value = false;
    return;
  }
  loading.value = true;
  try {
    const result = await client.getTrajectory(id);
    if (token !== request) return;
    // Large sessions open with turns folded so the first screen stays readable.
    if (result.nodes.length > PAGE)
      collapsed.value = new Set(result.nodes.filter((n) => n.kind === "turn").map((n) => n.id));
    trajectory.value = result;
    // Match the row by file path so one result never overwrites another row.
    list.value = list.value.map((s) => (s.path === result.summary.path ? result.summary : s));
  } catch (e) {
    if (token === request) error.value = t(e instanceof Error ? e.message : String(e));
  } finally {
    if (token === request) loading.value = false;
  }
}
onMounted(loadList);
watch(selected, load);
watch(
  () => props.data.scannedAt,
  () => loadList(),
);
onScopeDispose(() => {
  disposed = true;
  request += 1;
  listRequest += 1;
});

function toggle(id: string) {
  const next = new Set(collapsed.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  collapsed.value = next;
}
function focus(id: string | null) {
  if (!id || !trajectory.value) return;
  const next = new Set(collapsed.value);
  ancestors(trajectory.value, id).forEach((a) => next.delete(a));
  collapsed.value = next;
  focused.value = id;
  const index = flattenTrajectory(trajectory.value, next).findIndex((r) => r.node.id === id);
  if (index >= limit.value) limit.value = index + 20;
  requestAnimationFrame(() =>
    document.querySelector(`[data-node="${CSS.escape(id)}"]`)?.scrollIntoView({ block: "center" }),
  );
}

const icons = { session: Terminal, turn: MessageSquare, agent: Bot, tool: Wrench, mcp: Plug };
const kindLabel = (kind: string) =>
  t(
    ({ session: "Session", turn: "Turn", agent: "Subagent", tool: "Tool", mcp: "MCP" } as const)[
      kind as "tool"
    ] || kind,
  );
const statusLabel = (status: string) =>
  t(
    (
      {
        ok: "Completed",
        error: "Error",
        aborted: "Aborted",
        unpaired: "No result recorded",
        pending: "Waiting for result",
      } as Record<string, string>
    )[status] || status,
  );
function nodeName(node: TrajectoryNode) {
  if (node.kind === "session") return t("Session");
  const turn = /^Turn (\d+)$/.exec(node.name);
  return turn ? t("Turn {0}", turn[1]) : node.name;
}
const agentName = (label: string) =>
  label === "main" ? t("Main agent") : label === "subagent" ? t("Subagent") : label;
const projectName = (s: TrajectorySummary) =>
  s.project === "Unknown project" ? t(s.project) : s.project.split(/[\\/]/).pop() || s.project;
const clock = (ms: number) =>
  new Date(ms).toLocaleString(locale.value, {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
function details(node: TrajectoryNode) {
  const parts = [
    `${kindLabel(node.kind)} · ${nodeName(node)}`,
    `${t("Starts at")} +${formatDuration(node.start - range.value.start)}`,
    `${t("Duration")} ${formatDuration(node.duration)}`,
    statusLabel(node.status),
  ];
  const gap = gaps.value.get(node.id);
  if (gap !== undefined) parts.push(`${t("Gap after previous step")} ${formatDuration(gap)}`);
  if (node.inputLen) parts.push(`${t("Input")} ${bytes(node.inputLen)}`);
  if (node.outputLen) parts.push(`${t("Result")} ${bytes(node.outputLen)}`);
  if (node.agentLabel !== "main") parts.push(agentName(node.agentLabel));
  return parts.join("\n");
}
</script>
<template>
  <PageHeading :title="t('Traces')">
    <ContextHelp :label="t('Trace data')">
      <p>
        {{
          t(
            "Traces keep only call structure, timestamps and tool names. Tool arguments and results are measured for length and a similarity hash, then discarded.",
          )
        }}
      </p>
      <p>
        {{
          t(
            "Durations are differences between adjacent recorded events. A loop is the same tool called with similar input at least 3 times.",
          )
        }}
      </p>
    </ContextHelp>
  </PageHeading>
  <div class="trace-layout">
    <section
      class="panel trace-list"
      :aria-label="t('Traceable sessions')"
    >
      <div class="section-heading">
        <div>
          <h2>{{ t("Sessions") }}</h2>
          <p>{{ t("{0} traceable sessions", sessions.length) }}</p>
        </div>
      </div>
      <div
        v-if="sessions.length"
        class="trace-session-list"
      >
        <button
          v-for="s in sessions"
          :key="s.path"
          :class="['trace-session', { active: s.sessionId === selected }]"
          :aria-current="s.sessionId === selected ? 'true' : undefined"
          @click="selected = s.sessionId"
        >
          <AgentIcon
            :id="s.agent"
            small
          />
          <span class="trace-session-text">
            <strong>{{ projectName(s) }}</strong>
            <small :title="s.sessionId">
              {{ s.sessionId.slice(0, 22) }}{{ s.sessionId.length > 22 ? "…" : "" }}
            </small>
            <small v-if="s.parsed">
              {{ t("{0} calls", s.tools + s.subagents) }} · {{ formatDuration(s.duration) }}
            </small>
            <small v-else>{{ t("Not analyzed yet") }} · {{ relativeTime(s.modified) }}</small>
          </span>
          <span class="trace-session-flags">
            <Badge
              v-if="s.loops"
              tone="amber"
            >
              <Repeat :size="11" />
              {{ s.loops }}
            </Badge>
            <Badge
              v-if="s.errors"
              tone="red"
            >
              <TriangleAlert :size="11" />
              {{ s.errors }}
            </Badge>
          </span>
        </button>
      </div>
      <EmptyState
        v-else-if="!listLoading"
        :title="t('No traceable sessions')"
        :description="
          t('Traces are available for Claude Code and Codex sessions found by the scanner.')
        "
      >
        <template #icon><Workflow :size="24" /></template>
      </EmptyState>
    </section>
    <section
      class="panel trace-detail"
      :aria-label="t('Execution trace')"
      :aria-busy="loading"
    >
      <template v-if="current">
        <div class="section-heading trace-heading">
          <div>
            <h2>
              {{ projectName(current) }}
              <Badge>{{ AGENT_META[current.agent]?.name || current.agent }}</Badge>
            </h2>
            <p :title="current.sessionId">
              {{ current.sessionId }}
              <template v-if="current.start">· {{ clock(current.start) }}</template>
              <template v-if="current.parentSessionId">
                · {{ t("Spawned by session {0}", current.parentSessionId.slice(0, 12)) }}
              </template>
            </p>
          </div>
          <button
            class="icon-button"
            :aria-label="t('Reveal session {0}', current.sessionId)"
            @click="emit('reveal', current.path)"
          >
            <ArrowUpRight :size="16" />
          </button>
        </div>
        <div
          v-if="trajectory"
          class="trace-stats"
        >
          <div>
            <span>{{ t("Duration") }}</span>
            <strong>{{ formatDuration(trajectory.summary.duration) }}</strong>
          </div>
          <div>
            <span>{{ t("Tool calls") }}</span>
            <strong>{{ trajectory.summary.tools }}</strong>
          </div>
          <div>
            <span>{{ t("Subagents") }}</span>
            <strong>{{ trajectory.summary.subagents }}</strong>
          </div>
          <div>
            <span>{{ t("Errors") }}</span>
            <strong>{{ trajectory.summary.errors }}</strong>
          </div>
          <div>
            <span>{{ t("Loops") }}</span>
            <strong>{{ trajectory.summary.loops }}</strong>
          </div>
          <button
            class="trace-slowest"
            :disabled="!trajectory.summary.slowestId"
            :aria-label="t('Show slowest step')"
            @click="focus(trajectory.summary.slowestId)"
          >
            <span>
              <Timer :size="12" />
              {{ t("Slowest step") }}
            </span>
            <strong>
              {{
                trajectory.summary.slowestId
                  ? formatDuration(trajectory.summary.slowestDuration)
                  : "—"
              }}
            </strong>
            <small>{{ trajectory.summary.slowestName }}</small>
          </button>
        </div>
        <div
          v-if="trajectory?.loops.length"
          class="trace-loops"
          role="group"
          :aria-label="t('Detected loops')"
        >
          <button
            v-for="loop in trajectory.loops"
            :key="loop.hash + loop.name + loop.agentLabel"
            class="trace-loop"
            @click="focus(loop.ids[0])"
          >
            <Repeat :size="13" />
            {{ t("{0} repeated {1}× with similar input", loop.name, loop.count) }}
            <small v-if="loop.agentLabel !== 'main'">· {{ agentName(loop.agentLabel) }}</small>
          </button>
        </div>
        <p
          v-if="trajectory?.summary.truncated"
          class="panel-note"
        >
          <TriangleAlert :size="13" />
          {{ t("Some records could not be included; this trace may be incomplete.") }}
        </p>
        <div
          v-if="loading"
          class="trace-wait"
        >
          <LoaderCircle
            class="spin"
            :size="18"
          />
          {{ t("Analyzing session structure…") }}
        </div>
        <div
          v-else-if="error"
          class="trace-wait error"
        >
          {{ error }}
        </div>
        <div
          v-else-if="trajectory"
          class="trace-timeline"
          role="tree"
          :aria-label="t('Call tree')"
        >
          <div
            class="trace-axis"
            aria-hidden="true"
          >
            <span>{{ t("Step") }}</span>
            <div>
              <i
                v-for="(tick, i) in ticks"
                :key="i"
                :style="{ left: `${(tick / range.span) * 100}%` }"
              >
                {{ formatDuration(tick) }}
              </i>
            </div>
          </div>
          <div
            v-for="row in rows.slice(0, limit)"
            :key="row.node.id"
            :data-node="row.node.id"
            :class="[
              'trace-row',
              row.node.kind,
              row.node.status,
              {
                slowest: row.node.id === trajectory.summary.slowestId,
                looping: row.node.looping,
                focused: row.node.id === focused,
              },
            ]"
            role="treeitem"
            :aria-level="row.depth + 1"
            :aria-expanded="row.children ? !collapsed.has(row.node.id) : undefined"
            :title="details(row.node)"
          >
            <div
              class="trace-label"
              :style="{ paddingLeft: `${row.depth * 16 + 6}px` }"
            >
              <button
                v-if="row.children"
                class="trace-toggle"
                :aria-label="
                  collapsed.has(row.node.id)
                    ? t('Expand {0}', nodeName(row.node))
                    : t('Collapse {0}', nodeName(row.node))
                "
                @click="toggle(row.node.id)"
              >
                <ChevronRight
                  v-if="collapsed.has(row.node.id)"
                  :size="13"
                />
                <ChevronDown
                  v-else
                  :size="13"
                />
              </button>
              <span
                v-else
                class="trace-toggle-space"
              />
              <component
                :is="icons[row.node.kind]"
                :size="13"
                class="trace-kind-icon"
              />
              <span class="trace-name">{{ nodeName(row.node) }}</span>
              <Badge
                v-if="row.node.kind === 'agent'"
                tone="purple"
              >
                {{ agentName(row.node.agentLabel) }}
              </Badge>
              <Badge
                v-if="row.node.kind === 'mcp'"
                tone="blue"
              >
                MCP
              </Badge>
              <Badge
                v-if="row.node.looping"
                tone="amber"
              >
                <Repeat :size="10" />
                ×{{ loops.get(row.node.id) }}
              </Badge>
              <Badge
                v-if="row.node.status === 'error'"
                tone="red"
              >
                {{ t("Error") }}
              </Badge>
              <Badge v-else-if="['unpaired', 'pending', 'aborted'].includes(row.node.status)">
                {{ statusLabel(row.node.status) }}
              </Badge>
              <Badge
                v-if="row.node.id === trajectory.summary.slowestId"
                tone="amber"
              >
                <Timer :size="10" />
                {{ t("Slowest") }}
              </Badge>
              <span class="trace-duration tabular">{{ formatDuration(row.node.duration) }}</span>
            </div>
            <div class="trace-track">
              <span
                class="trace-bar"
                :style="{
                  left: `${barGeometry(row.node, range).left}%`,
                  width: `${barGeometry(row.node, range).width}%`,
                }"
              />
            </div>
          </div>
          <button
            v-if="rows.length > limit"
            class="text-button trace-more"
            @click="limit += PAGE"
          >
            {{ t("Show {0} more steps", Math.min(PAGE, rows.length - limit)) }}
          </button>
        </div>
        <EmptyState
          v-if="trajectory && trajectory.nodes.length <= 1"
          :title="t('No tool calls recorded')"
          :description="t('This session has no tool or subagent calls to trace yet.')"
        >
          <template #icon><Workflow :size="24" /></template>
        </EmptyState>
      </template>
      <div
        v-else-if="listLoading"
        class="trace-wait"
      >
        <LoaderCircle
          class="spin"
          :size="18"
        />
      </div>
      <EmptyState
        v-else
        :title="t('Select a session')"
        :description="t('Choose a session to see its call tree and timeline.')"
      >
        <template #icon><Workflow :size="24" /></template>
      </EmptyState>
    </section>
  </div>
</template>
