<script setup lang="ts">
/** 自动任务的图标方块：底色表示触发方式，图标和线条颜色可以自选。 */
import { computed } from "vue";
import type { AutomationTrigger } from "@api/automation";
import { resolveColor, resolveIcon } from "./taskIcons";

const props = withDefaults(
  defineProps<{
    icon: string | null;
    color: string | null;
    kind: AutomationTrigger["kind"];
    /** 方块边长（px），图标按比例缩放。 */
    size?: number;
  }>(),
  { size: 40 },
);

const component = computed(() => resolveIcon(props.icon, props.kind));
</script>

<template>
  <span
    class="auto-task-icon"
    :class="`is-${kind}`"
    :style="{ width: `${size}px`, height: `${size}px`, color: resolveColor(color) }"
  >
    <component :is="component" :size="Math.round(size * 0.45)" />
  </span>
</template>
