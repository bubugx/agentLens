<script setup lang="ts">
import { computed } from "vue";
import { AGENT_META } from "../lib/types";
const props = defineProps<{ id: string; small?: boolean }>();
const meta = computed(
  () => AGENT_META[props.id] || { symbol: "·", color: "#698578", light: "#e8eeeb" },
);
</script>
<template>
  <span
    :class="['agent-icon', `agent-${id}`, { small }]"
    :style="{ '--agent-color': meta.color, '--agent-light': meta.light }"
    aria-hidden="true"
  >
    <svg
      viewBox="0 0 24 24"
      fill="none"
      focusable="false"
    >
      <g
        v-if="id === 'claude'"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
      >
        <path d="M12 2.5v19M2.5 12h19M5.3 5.3l13.4 13.4M5.3 18.7 18.7 5.3" />
      </g>
      <g v-else-if="id === 'codex'">
        <path
          d="m12 3 7.8 4.5v9L12 21l-7.8-4.5v-9L12 3Z"
          stroke="currentColor"
          stroke-width="1.6"
        />
        <path
          d="m4.4 7.6 7.6 4.5 7.6-4.5M12 12v8.5M8 5.4l8 4.5v9"
          stroke="currentColor"
          stroke-width="1.5"
        />
      </g>
      <g
        v-else-if="id === 'cursor'"
        transform="translate(-0.5 0)"
      >
        <path
          d="m5 3 15 9-7 2-3 7L5 3Z"
          fill="currentColor"
        />
        <path
          d="m5 3 8 11"
          stroke="white"
          stroke-width="1.2"
          opacity=".7"
        />
      </g>
      <path
        v-else-if="id === 'gemini'"
        d="M12 2C13.3 8.1 15.9 10.7 22 12c-6.1 1.3-8.7 3.9-10 10C10.7 15.9 8.1 13.3 2 12 8.1 10.7 10.7 8.1 12 2Z"
        fill="currentColor"
      />
      <path
        v-else-if="id === 'opencode'"
        d="M8 8V5a3 3 0 1 0-3 3h14a3 3 0 1 0-3-3v14a3 3 0 1 0 3-3H5a3 3 0 1 0 3 3V8Z"
        stroke="currentColor"
        stroke-width="1.8"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
      <path
        v-else-if="id === 'aider'"
        d="M7.2 7.3C8.1 5.8 10 5 12 5c3.3 0 5 1.8 5 4.7V19m0-8.8h-5.8C8 10.2 6 11.8 6 14.6S8 19 10.8 19c3.5 0 6.2-2.3 6.2-5.6"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
      <path
        v-else-if="id === 'unknown'"
        d="m12 3 9 9-9 9-9-9 9-9Z"
        stroke="currentColor"
        stroke-width="1.7"
      />
      <g
        v-else-if="id === 'devin'"
        transform="translate(1 1) scale(0.0518)"
        fill="currentColor"
      >
        <path
          d="M70 159.333V91.3471C70 88.3592 71.594 85.5983 74.1816 84.1044L133.043 50.1205C135.631 48.6265 138.819 48.6265 141.407 50.1205L200.269 84.1044C202.856 85.5983 204.45 88.3592 204.45 91.3471V126.068C204.708 137.606 210.806 148.734 221.531 154.926C232.256 161.117 244.942 160.834 255.063 155.289L285.132 137.929C287.719 136.435 290.907 136.435 293.495 137.929L352.357 171.913C354.944 173.406 356.538 176.167 356.538 179.155V247.123C356.538 250.111 354.944 252.872 352.357 254.366L293.495 288.35C290.907 289.844 287.719 289.844 285.132 288.35L255.306 271.13C245.146 265.456 232.344 265.117 221.534 271.358C210.809 277.55 204.711 288.678 204.453 300.215V334.926C204.453 337.914 202.859 340.675 200.271 342.169L141.41 376.153C138.822 377.647 135.634 377.647 133.046 376.153L74.1845 342.169C71.5969 340.675 70.0028 337.914 70.0028 334.926V266.959C70.0029 263.971 71.5969 261.21 74.1845 259.716L133.046 225.732C135.634 224.238 138.822 224.238 141.41 225.732L171.547 243.132C181.656 248.638 194.306 248.906 205.005 242.729C215.815 236.488 221.922 225.231 222.088 213.595C221.83 202.057 215.732 189.737 205.008 183.545C194.283 177.353 181.597 177.636 171.476 183.181L141.269 200.72C138.67 202.229 135.461 202.228 132.864 200.716L74.1576 166.562C71.5835 165.065 70 162.311 70 159.333Z"
        />
      </g>
      <text
        v-else
        x="12"
        y="12"
        dy=".35em"
        text-anchor="middle"
        fill="currentColor"
        font-size="15"
        font-weight="550"
      >
        {{ meta.symbol }}
      </text>
    </svg>
  </span>
</template>
