<script setup lang="ts">
/**
 * 复合筛选菜单：左侧是筛选类别，右侧是所选类别的选项（多选，即时生效）。
 */
import { computed, ref, watch } from "vue";
import { Check, ChevronRight, ListFilter, Search } from "lucide-vue-next";
import { i18n } from "@language";
import SLPopover from "@components/common/SLPopover.vue";
import type { FilterCategory, FilterOption } from "./filters";

const props = defineProps<{ categories: FilterCategory[] }>();
const model = defineModel<Record<string, string[]>>({ required: true });

const open = ref(false);
const activeKey = ref(props.categories[0]?.key ?? "");
const query = ref("");

watch(
  () => props.categories.map((category) => category.key).join(),
  () => {
    if (!props.categories.some((category) => category.key === activeKey.value)) {
      activeKey.value = props.categories[0]?.key ?? "";
    }
  },
);
watch(activeKey, () => (query.value = ""));

const active = computed(() =>
  props.categories.find((category) => category.key === activeKey.value),
);
const anySelected = computed(() => Object.values(model.value).some((values) => values.length > 0));

const visibleGroups = computed(() => {
  const options = (active.value?.options ?? []).filter((option) =>
    option.label.toLowerCase().includes(query.value.trim().toLowerCase()),
  );
  const groups = new Map<string, FilterOption[]>();
  for (const option of options) {
    const key = option.group ?? "";
    groups.set(key, [...(groups.get(key) ?? []), option]);
  }
  return [...groups.entries()];
});

function isSelected(value: string): boolean {
  return model.value[activeKey.value]?.includes(value) ?? false;
}

function toggle(value: string) {
  const current = model.value[activeKey.value] ?? [];
  const next = current.includes(value)
    ? current.filter((item) => item !== value)
    : [...current, value];
  model.value = { ...model.value, [activeKey.value]: next };
}

function hasSelection(key: string): boolean {
  return (model.value[key]?.length ?? 0) > 0;
}

function reset() {
  model.value = Object.fromEntries(props.categories.map((category) => [category.key, []]));
}
</script>

<template>
  <SLPopover v-model:open="open">
    <template #trigger="{ toggle: toggleOpen }">
      <button
        type="button"
        class="auto-tool-btn"
        :class="{ 'is-active': anySelected, 'is-open': open }"
        :aria-expanded="open"
        @click="toggleOpen"
      >
        <ListFilter :size="15" />
        {{ i18n.t("automation.filter") }}
      </button>
    </template>

    <div class="auto-filter">
      <div class="auto-filter-categories">
        <button
          v-for="category in categories"
          :key="category.key"
          type="button"
          class="auto-filter-category"
          :class="{ 'is-active': category.key === activeKey }"
          @click="activeKey = category.key"
          @mouseenter="activeKey = category.key"
        >
          <span>{{ category.label }}</span>
          <span v-if="hasSelection(category.key)" class="auto-filter-dot" aria-hidden="true"></span>
          <ChevronRight :size="14" class="auto-filter-chevron" />
        </button>
        <div class="auto-filter-footer">
          <button type="button" class="auto-link-btn" :disabled="!anySelected" @click="reset">
            {{ i18n.t("automation.filter_reset") }}
          </button>
        </div>
      </div>

      <div class="auto-filter-options">
        <label v-if="(active?.options.length ?? 0) > 8" class="auto-filter-search">
          <Search :size="14" />
          <input v-model="query" :placeholder="i18n.t('automation.filter_search')" />
        </label>
        <div class="auto-filter-scroll" role="menu">
          <div
            v-for="[group, options] in visibleGroups"
            :key="group"
            class="auto-filter-group"
            role="group"
            :aria-label="group || undefined"
          >
            <span v-if="group" class="auto-filter-group-label">{{ group }}</span>
            <button
              v-for="option in options"
              :key="option.value"
              type="button"
              role="menuitemcheckbox"
              class="auto-filter-option"
              :aria-checked="isSelected(option.value)"
              @click="toggle(option.value)"
            >
              <span class="auto-check" :class="{ 'is-checked': isSelected(option.value) }">
                <Check v-if="isSelected(option.value)" :size="12" />
              </span>
              <span class="auto-filter-option-label">{{ option.label }}</span>
            </button>
          </div>
          <p v-if="visibleGroups.length === 0" class="auto-filter-empty">
            {{ i18n.t("automation.filter_no_options") }}
          </p>
        </div>
      </div>
    </div>
  </SLPopover>
</template>
