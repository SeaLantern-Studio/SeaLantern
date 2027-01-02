<script setup lang="ts">
/**
 * 自定义规则里的一个正则：标签、输入框、“编辑”按钮和编辑弹窗。前缀和正文各用一个，
 * 除了作用在一行日志的哪一段（`part`），写法和行为完全一样。
 *
 * 根节点是几个并列的元素，放进父级的两列网格里：标签一列，输入框一列。
 */
import { ref } from "vue";
import { Pencil } from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationLogFormat, LogPart } from "@api/automation";
import PatternEditorDialog from "./PatternEditorDialog.vue";

const pattern = defineModel<string>({ required: true });

defineProps<{
  part: LogPart;
  error?: string;
  logFormat: AutomationLogFormat | null;
}>();

const emit = defineEmits<{
  /** 打开日志格式弹窗。 */
  editLogFormat: [];
}>();

/** 输入框里的示例写法。 */
const PLACEHOLDERS: Record<LogPart, string> = {
  prefix: "(?<level>WARN|ERROR)",
  body: "^(?<player>\\w+) joined the game",
};

const editing = ref(false);
</script>

<template>
  <span class="auto-regex-label">{{ i18n.t(`automation.pattern_part_${part}`) }}</span>
  <div class="auto-inline">
    <cmz-input
      v-model="pattern"
      :placeholder="PLACEHOLDERS[part]"
      class="auto-mono auto-grow"
      spellcheck="false"
      :invalid="!!error"
    />
    <cmz-button variant="outline" size="sm" @click="editing = true">
      <Pencil :size="14" />
      {{ i18n.t("automation.pattern_edit") }}
    </cmz-button>
  </div>
  <p v-if="error" class="auto-error auto-regex-error">{{ error }}</p>
  <PatternEditorDialog
    :visible="editing"
    :part="part"
    :pattern="pattern"
    :log-format="logFormat"
    @close="editing = false"
    @apply="(value: string) => (pattern = value)"
    @edit-log-format="emit('editLogFormat')"
  />
</template>
