<script setup lang="ts">
/**
 * 步骤列表（递归）：带分支的步骤（监听、判断、循环）下方用一条连接线挂出分支，
 * 每条分支以一个胶囊标签开头。
 */
import { computed, ref } from "vue";
import { Info, Plus } from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationAction, AutomationActionKind } from "@api/automation";
import SLPopover from "@components/common/SLPopover.vue";
import { ACTION_GROUPS, ACTION_ICONS, actionKindLabel, describeAction } from "./automationText";
import { createAction } from "./actionTree";

const props = defineProps<{
  actions: AutomationAction[];
  selectedId: string | null;
  depth: number;
  maxDepth: number;
  /** 校验出问题的步骤。 */
  invalidIds: Set<string>;
  /** 每一步是第几步（整棵树从上往下连续数）。 */
  numbers: Map<string, number>;
  /** 这一层在不在循环体里：“跳出循环”“下一轮”只在循环里出现。 */
  inLoop: boolean;
  /** 会提前开始监听的监听步骤（后端算的）。 */
  earlyListens: Set<string>;
}>();

const emit = defineEmits<{ select: [id: string] }>();

const addOpen = ref(false);

function add(kind: AutomationActionKind) {
  const action = createAction(kind);
  props.actions.push(action);
  addOpen.value = false;
  emit("select", action.id);
}

/** 带分支的步骤：监听、判断、循环都算一层嵌套，一起受嵌套层数限制。 */
const BRANCHING = new Set<AutomationActionKind>(["listen", "if", "loop"]);

/** 添加面板里的分组：不在循环里时不显示“跳出循环”“下一轮”。 */
const menuGroups = computed(() =>
  ACTION_GROUPS.map((group) => ({
    key: group.key,
    kinds: group.kinds.filter((kind) => props.inLoop || (kind !== "break" && kind !== "continue")),
  })),
);

/**
 * 菜单里能不能选（只是引导，后端保存时会检查层数和“跳出循环”的位置）：
 * 点菜单时就要知道，不能等后端查询。
 */
function canAdd(kind: AutomationActionKind): boolean {
  return !BRANCHING.has(kind) || props.depth < props.maxDepth;
}

interface Branch {
  key: string;
  /** 连接线和标签的颜色。 */
  tone: "is-match" | "is-timeout";
  label: string;
  actions: AutomationAction[];
  inLoop: boolean;
  /** 执行时走不到（关掉了退出条件的循环的第二个分支）：灰显，仍可编辑，保存时照样检查。 */
  unreachable?: boolean;
}

/**
 * 一个步骤下面挂的分支。循环的第二个分支在设了退出条件时出现；关掉退出条件后
 * 里面还有步骤就灰显留着，空的就不显示。
 */
function branches(action: AutomationAction): Branch[] {
  const t = (key: string) => i18n.t(`automation.${key}`);
  switch (action.kind) {
    case "listen":
      return [
        {
          key: "match",
          tone: "is-match",
          label: t("branch_match"),
          actions: action.on_match,
          inLoop: props.inLoop,
        },
        {
          key: "timeout",
          tone: "is-timeout",
          label: t("branch_timeout"),
          actions: action.on_timeout,
          inLoop: props.inLoop,
        },
      ];
    case "if":
      return [
        {
          key: "true",
          tone: "is-match",
          label: t("branch_true"),
          actions: action.on_true,
          inLoop: props.inLoop,
        },
        {
          key: "false",
          tone: "is-timeout",
          label: t("branch_false"),
          actions: action.on_false,
          inLoop: props.inLoop,
        },
      ];
    case "loop":
      return [
        {
          key: "body",
          tone: "is-match",
          label: t("branch_loop_body"),
          actions: action.body,
          inLoop: true,
        },
        ...(action.exit || action.on_exit_unmet.length > 0
          ? [
              {
                key: "unmet",
                tone: "is-timeout" as const,
                label: t("branch_exit_unmet"),
                actions: action.on_exit_unmet,
                // 跑满之后才执行，已经不在这个循环里了
                inLoop: props.inLoop,
                unreachable: !action.exit,
              },
            ]
          : []),
      ];
    default:
      return [];
  }
}
</script>

<template>
  <ol class="auto-steps">
    <li v-for="action in actions" :key="action.id" class="auto-step-item">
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
          v-if="earlyListens.has(action.id)"
          :content="i18n.t('automation.listen_early_hint')"
          class="auto-step-info"
        >
          <Info :size="14" />
        </cmz-tooltip>
      </button>

      <div v-if="branches(action).length > 0" class="auto-branches">
        <div
          v-for="branch in branches(action)"
          :key="branch.key"
          class="auto-branch"
          :class="[branch.tone, { 'is-unreachable': branch.unreachable }]"
        >
          <span class="auto-branch-label">{{ branch.label }}</span>
          <ActionList
            :actions="branch.actions"
            :selected-id="selectedId"
            :depth="depth + 1"
            :max-depth="maxDepth"
            :invalid-ids="invalidIds"
            :numbers="numbers"
            :in-loop="branch.inLoop"
            :early-listens="earlyListens"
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
        <div class="auto-add-panel">
          <section v-for="group in menuGroups" :key="group.key" class="auto-add-group">
            <h5 class="auto-add-group-title">
              {{ i18n.t(`automation.action_group_${group.key}`) }}
            </h5>
            <button
              v-for="kind in group.kinds"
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
          </section>
        </div>
      </SLPopover>
    </li>
  </ol>
</template>
