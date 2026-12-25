<script setup lang="ts">
import { computed, useTemplateRef } from "vue";
import type { ConsoleLogStyle } from "@api/settings";
import ConsoleInput from "@components/console/ConsoleInput.vue";
import ConsoleLogList from "@components/console/ConsoleLogList.vue";
import type { ConsoleLine } from "@components/console/logLine";

interface Props {
  lines: ConsoleLine[];
  /** 一行日志都没有时显示的文字。 */
  placeholder: string;
  consoleFontSize: number;
  consoleFontFamily: string;
  consoleLetterSpacing?: number;
  history?: string[];
  completionMd?: string;
  logStyle?: ConsoleLogStyle;
  showLineNumber?: boolean;
  query?: string;
  currentMatch?: number | null;
}

const props = withDefaults(defineProps<Props>(), {
  consoleLetterSpacing: 0,
  history: () => [],
  completionMd: "",
  logStyle: "tags",
  query: "",
  currentMatch: null,
});

const emit = defineEmits<{
  (e: "command", text: string): void;
  (e: "overwrite", text: string): void;
}>();

const listRef = useTemplateRef<InstanceType<typeof ConsoleLogList>>("list");

function doScroll(): void {
  listRef.value?.scrollToBottom();
}

const consoleStyle = computed(() => ({
  "--cmz-font-mono": props.consoleFontFamily || "var(--sl-font-mono)",
  "--cmz-font-size-base": `${props.consoleFontSize}px`,
  letterSpacing: `${props.consoleLetterSpacing ?? 0}px`,
}));

const inputRef = useTemplateRef<InstanceType<typeof ConsoleInput>>("input");

function revealLine(id: number): void {
  listRef.value?.revealLine(id);
}

function fillCommand(command: string): void {
  inputRef.value?.fill(command);
}

defineExpose({ doScroll, revealLine, fillCommand });
</script>

<template>
  <ConsoleLogList
    ref="list"
    :style="consoleStyle"
    :lines="lines"
    :log-style="logStyle"
    :show-line-number="showLineNumber"
    :placeholder="lines.length === 0 ? placeholder : ''"
    :query="query"
    :current-match="currentMatch"
    @activate="inputRef?.focus()"
  />
  <ConsoleInput
    ref="input"
    :style="consoleStyle"
    :history="history"
    :completion-md="completionMd"
    @command="(text: string) => emit('command', text)"
    @overwrite="(text: string) => emit('overwrite', text)"
  >
    <template #prefix>
      <slot name="input-prefix" />
    </template>
  </ConsoleInput>
</template>
