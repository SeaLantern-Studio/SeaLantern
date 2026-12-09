<script setup lang="ts">
/** 步骤列表（递归）：监听步骤下方用一条连接线挂出两条分支，每条分支以一个胶囊标签开头。 */
import { ref } from "vue";
import { Info, Plus } from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationAction, AutomationActionKind } from "@api/automation";
import SLPopover from "@components/common/SLPopover.vue";
import { ACTION_ICONS, ACTION_KINDS, actionKindLabel, describeAction } from "./automationText";
import { createAction, listensEarly } from "./actionTree";

const props = defineProps<{
  actions: AutomationAction[];
  selectedId: string | null;
  depth: number;
  maxDepth: number;
  /** 校验出问题的步骤。 */
  invalidIds: Set<string>;
  /** 每一步是第几步（整棵树从上往下连续数）。 */
  numbers: Map<string, number>;
}>();

const emit = defineEmits<{ select: [id: string] }>();

const addOpen = ref(false);

function add(kind: AutomationActionKind) {
  const action = createAction(kind);
  props.actions.push(action);
  addOpen.value = false;
  emit("select", action.id);
}

function canAdd(kind: AutomationActionKind): boolean {
  return kind !== "listen" || props.depth < props.maxDepth;
}
</script>

<template>
  <ol class="auto-steps">
    <li v-for="(action, index) in actions" :key="action.id" class="auto-step-item">
      <button
        type="button"
        class="auto-step"
        :class="{
          'is-selected': action.id === selectedId,
          'is-invalid': invalidIds.has(action.id),
        }"
        @click="emit('select', action.id)"
      >
        <span class="auto-step-index">{{ numbers.get(action.id) }}</span>
        <template v-if="action.kind === 'command'">
          <span class="auto-step-prompt" aria-hidden="true">&gt;</span>
          <span class="auto-step-command" :class="{ 'is-empty': !action.text.trim() }">
            {{ describeAction(action) }}
          </span>
        </template>
        <template v-else>
          <component :is="ACTION_ICONS[action.kind]" :size="15" class="auto-step-icon" />
          <span class="auto-step-kind">{{ actionKindLabel(action.kind) }}</span>
          <span class="auto-step-desc">{{ describeAction(action) }}</span>
        </template>
        <cmz-tooltip
          v-if="listensEarly(actions, index)"
          :content="i18n.t('automation.listen_early_hint')"
          class="auto-step-info"
        >
          <Info :size="14" />
        </cmz-tooltip>
      </button>

      <div v-if="action.kind === 'listen'" class="auto-branches">
        <div class="auto-branch is-match">
          <span class="auto-branch-label">{{ i18n.t("automation.branch_match") }}</span>
          <ActionList
            :actions="action.on_match"
            :selected-id="selectedId"
            :depth="depth + 1"
            :max-depth="maxDepth"
            :invalid-ids="invalidIds"
            :numbers="numbers"
            @select="(id: string) => emit('select', id)"
          />
        </div>
        <div class="auto-branch is-timeout">
          <span class="auto-branch-label">{{ i18n.t("automation.branch_timeout") }}</span>
          <ActionList
            :actions="action.on_timeout"
            :selected-id="selectedId"
            :depth="depth + 1"
            :max-depth="maxDepth"
            :invalid-ids="invalidIds"
            :numbers="numbers"
            @select="(id: string) => emit('select', id)"
          />
        </div>
      </div>
    </li>

    <li class="auto-step-add-item">
      <SLPopover v-model:open="addOpen">
        <template #trigger="{ toggle }">
          <button type="button" class="auto-step-add" @click="toggle">
            <Plus :size="14" />
            {{ i18n.t("automation.add_step") }}
          </button>
        </template>
        <div class="auto-menu">
          <button
            v-for="kind in ACTION_KINDS"
            :key="kind"
            type="button"
            class="auto-menu-item"
            :disabled="!canAdd(kind)"
            :title="canAdd(kind) ? undefined : i18n.t('automation.max_depth_reached')"
            @click="add(kind)"
          >
            <component :is="ACTION_ICONS[kind]" :size="15" />
            {{ actionKindLabel(kind) }}
          </button>
        </div>
      </SLPopover>
    </li>
  </ol>
</template>
