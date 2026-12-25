<script setup lang="ts">
import type { ConsoleLogStyle } from "@api/settings";
import type { ConsoleLine } from "@components/console/logLine";

defineProps<{
  lines: ConsoleLine[];
  logStyle: ConsoleLogStyle;
}>();

/** 和样式里 .console-line 的行距一致，用来估算还没画出来的块有多高。 */
const LINE_HEIGHT_EM = 1.45;
</script>

<template>
  <div
    class="console-log-chunk"
    :style="{ containIntrinsicBlockSize: `auto ${lines.length * LINE_HEIGHT_EM}em` }"
  >
    <div
      v-for="line in lines"
      :key="line.id"
      class="console-line"
      :class="`is-${line.type}`"
      :data-line="line.id"
      :data-sequence="line.sequence"
    >
      <template v-if="logStyle === 'tags'">
        <span
          v-for="(tag, index) in line.tags"
          :key="index"
          class="console-tag"
          :class="`console-tag--${tag.kind}`"
          >{{ tag.text.slice(1, -1) }}</span
        >
        <span class="console-text">{{ line.body }}</span>
      </template>
      <span v-else-if="logStyle === 'colored'" class="console-text"
        ><span
          v-for="(segment, index) in line.segments"
          :key="index"
          :class="segment.kind && `console-prefix--${segment.kind}`"
          >{{ segment.text }}</span
        ></span
      >
      <span v-else class="console-text">{{ line.text }}</span>
    </div>
  </div>
</template>
