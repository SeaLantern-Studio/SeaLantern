<script setup lang="ts">
/**
 * 条件编辑弹窗里的一组条件（递归）：组头选“全部／任一”，下面一行一个条件，子组画成一个框。
 * 每一行前面写连接词（且／或），读起来像一句话。
 */
import { computed, ref, toRaw } from "vue";
import { ChevronDown, ChevronUp, Plus, Trash2, X } from "lucide-vue-next";
import { i18n } from "@language";
import type { Condition, ConditionGroup } from "@api/automation";
import CompareOpPicker from "./CompareOpPicker.vue";
import { describeConditions } from "../automationText";
import { emptyCondition, emptyConditionGroup } from "../actionTree";

const props = defineProps<{
  group: ConditionGroup;
  /** 最外层的组：组本身不能删，也不能删到一项都不剩（子组里的可以删光，后端会提示）。 */
  root?: boolean;
}>();

const emit = defineEmits<{
  remove: [];
  /** 某个输入框拿到焦点：变量点一下插入到这里。 */
  focusField: [condition: Condition, side: "left" | "right", input: HTMLInputElement];
}>();

/**
 * 每一项一个固定的 key：用下标的话删掉中间一项，后面各项的输入框状态（光标、子组收起）
 * 会错位到别的项上。按对象本身记，对象没了自动回收。
 */
const itemKeys = new WeakMap<object, number>();
let nextKey = 0;
function itemKey(item: object): number {
  const raw = toRaw(item);
  let key = itemKeys.get(raw);
  if (key === undefined) {
    key = nextKey++;
    itemKeys.set(raw, key);
  }
  return key;
}

/** 子组可以收起，收起后组头只显示这一组条件的摘要。只是界面状态，不保存。 */
const collapsed = ref(false);

const joinTabs = computed(() => [
  { key: "all", label: i18n.t("automation.join_tab_all") },
  { key: "any", label: i18n.t("automation.join_tab_any") },
]);

const joiner = computed(() =>
  i18n.t(props.group.join === "all" ? "automation.join_and" : "automation.join_or"),
);

function focusIn(event: FocusEvent, condition: Condition, side: "left" | "right") {
  if (event.target instanceof HTMLInputElement) emit("focusField", condition, side, event.target);
}

function removeItem(index: number) {
  props.group.items.splice(index, 1);
}
</script>

<template>
  <div class="auto-cond-group" :class="{ 'is-root': root }">
    <header class="auto-cond-group-head">
      <span v-if="collapsed" class="auto-cond-group-summary auto-mono" @click="collapsed = false">
        {{
          group.items.length > 0
            ? describeConditions(group)
            : i18n.t("automation.condition_group_empty")
        }}
      </span>
      <template v-else>
        <span>{{ i18n.t("automation.condition_group_prefix") }}</span>
        <cmz-tab-bar
          :model-value="group.join"
          :tabs="joinTabs"
          class="auto-fit"
          :level="2"
          @update:model-value="group.join = $event === 'any' ? 'any' : 'all'"
        />
        <span>{{ i18n.t("automation.condition_group_suffix") }}</span>
      </template>
      <div v-if="!root" class="auto-cond-group-tools">
        <cmz-tooltip :content="i18n.t('automation.condition_remove_group')">
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            class="auto-danger-btn"
            :aria-label="i18n.t('automation.condition_remove_group')"
            @click="emit('remove')"
          >
            <Trash2 :size="14" />
          </cmz-button>
        </cmz-tooltip>
        <button
          type="button"
          class="auto-cond-collapse"
          :aria-label="
            i18n.t(collapsed ? 'automation.condition_expand' : 'automation.condition_collapse')
          "
          :aria-expanded="!collapsed"
          @click="collapsed = !collapsed"
        >
          <ChevronDown v-if="collapsed" :size="16" />
          <ChevronUp v-else :size="16" />
        </button>
      </div>
    </header>

    <template v-if="!collapsed">
      <div v-for="(item, index) in group.items" :key="itemKey(item)" class="auto-cond-item">
        <span class="auto-cond-joiner" :class="{ 'is-first': index === 0 }">{{ joiner }}</span>
        <div v-if="item.kind === 'condition'" class="auto-cond-row">
          <cmz-input
            v-model="item.left"
            class="auto-mono auto-cond-side"
            :placeholder="i18n.t('automation.condition_left_placeholder')"
            @focusin="(event: FocusEvent) => focusIn(event, item, 'left')"
          />
          <CompareOpPicker v-model="item.op" />
          <cmz-input
            v-model="item.right"
            class="auto-mono auto-cond-side"
            :placeholder="i18n.t('automation.condition_right_placeholder')"
            @focusin="(event: FocusEvent) => focusIn(event, item, 'right')"
          />
          <cmz-button
            variant="ghost"
            size="sm"
            icon-only
            :disabled="root && group.items.length === 1"
            :aria-label="i18n.t('automation.condition_remove')"
            @click="removeItem(index)"
          >
            <X :size="14" />
          </cmz-button>
        </div>
        <ConditionGroupEditor
          v-else
          :group="item"
          @remove="removeItem(index)"
          @focus-field="(condition, side, input) => emit('focusField', condition, side, input)"
        />
      </div>
      <p v-if="group.items.length === 0" class="auto-hint">
        {{ i18n.t("automation.condition_group_empty") }}
      </p>

      <div class="auto-cond-add">
        <button type="button" class="auto-cond-add-btn" @click="group.items.push(emptyCondition())">
          <Plus :size="14" />
          {{ i18n.t("automation.condition_add") }}
        </button>
        <button
          type="button"
          class="auto-cond-add-btn"
          @click="group.items.push({ kind: 'group', ...emptyConditionGroup() })"
        >
          <Plus :size="14" />
          {{ i18n.t("automation.condition_add_group") }}
        </button>
      </div>
    </template>
  </div>
</template>
