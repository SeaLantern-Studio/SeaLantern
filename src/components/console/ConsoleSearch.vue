<script setup lang="ts">
import { useTemplateRef } from "vue";
import { ChevronDown, ChevronUp, Search, X } from "lucide-vue-next";
import SLTooltip from "@components/common/SLTooltip.vue";
import { i18n } from "@language";

defineProps<{
  /** 当前是第几条，从 1 开始。 */
  position: number;
  total: number;
}>();

const emit = defineEmits<{
  (e: "previous"): void;
  (e: "next"): void;
}>();

const query = defineModel<string>({ required: true });
const inputRef = useTemplateRef<HTMLInputElement>("input");

function onKeydown(event: KeyboardEvent) {
  // 输入法组字时的回车和 Esc 是给输入法用的
  if (event.isComposing) return;
  if (event.key === "Enter") {
    event.preventDefault();
    if (event.shiftKey) emit("next");
    else emit("previous");
  } else if (event.key === "Escape") {
    query.value = "";
  }
}

function clear() {
  query.value = "";
  inputRef.value?.focus();
}

defineExpose({
  focus() {
    inputRef.value?.focus();
    inputRef.value?.select();
  },
});
</script>

<template>
  <div class="console-search">
    <label class="console-search-field">
      <Search :size="14" aria-hidden="true" />
      <input
        ref="input"
        v-model="query"
        type="text"
        spellcheck="false"
        autocomplete="off"
        :placeholder="i18n.t('console.search_log')"
        :aria-label="i18n.t('console.search_log')"
        @keydown="onKeydown"
      />
    </label>
    <template v-if="query.trim()">
      <span class="console-search-count" role="status">
        {{ total > 0 ? `${position}/${total}` : i18n.t("console.search_no_match") }}
      </span>
      <SLTooltip :content="i18n.t('console.search_previous')">
        <cmz-button
          variant="ghost"
          size="sm"
          icon-only
          :disabled="total === 0"
          :aria-label="i18n.t('console.search_previous')"
          @click="emit('previous')"
        >
          <ChevronUp :size="16" />
        </cmz-button>
      </SLTooltip>
      <SLTooltip :content="i18n.t('console.search_next')">
        <cmz-button
          variant="ghost"
          size="sm"
          icon-only
          :disabled="total === 0"
          :aria-label="i18n.t('console.search_next')"
          @click="emit('next')"
        >
          <ChevronDown :size="16" />
        </cmz-button>
      </SLTooltip>
      <SLTooltip :content="i18n.t('console.search_clear')">
        <cmz-button
          variant="ghost"
          size="sm"
          icon-only
          :aria-label="i18n.t('console.search_clear')"
          @click="clear"
        >
          <X :size="16" />
        </cmz-button>
      </SLTooltip>
    </template>
  </div>
</template>
