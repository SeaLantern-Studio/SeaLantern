<script setup lang="ts">
/** 编辑页的图标选择：点图标方块弹出面板，上面选线条颜色，下面按分组选图标。 */
import { computed, nextTick, ref, watch } from "vue";
import { Check } from "lucide-vue-next";
import { i18n } from "@language";
import type { AutomationTrigger } from "@api/automation";
import SLPopover from "@components/common/SLPopover.vue";
import TaskIcon from "../TaskIcon.vue";
import { DEFAULT_ICONS, ICON_COLORS, ICON_GROUPS, resolveColor } from "../taskIcons";

const icon = defineModel<string | null>("icon", { required: true });
const color = defineModel<string | null>("color", { required: true });
const props = defineProps<{ kind: AutomationTrigger["kind"] }>();

/** 面板里图标的颜色：选了预设色用预设色，否则跟随触发方式。 */
const strokeColor = computed(
  () =>
    resolveColor(color.value) ??
    (props.kind === "schedule" ? "var(--sl-primary)" : "var(--sl-warning)"),
);

const currentIcon = computed(() => icon.value ?? DEFAULT_ICONS[props.kind]);

const open = ref(false);
const groupsRef = ref<HTMLElement>();

// 打开时把选中的图标滚进视野
watch(open, async (value) => {
  if (!value) return;
  await nextTick();
  const list = groupsRef.value;
  const active = list?.querySelector<HTMLElement>(".auto-icon-option.is-active");
  if (!list || !active) return;
  const top = active.offsetTop - list.offsetTop;
  if (top + active.offsetHeight > list.clientHeight) list.scrollTop = top - list.clientHeight / 2;
});

function reset() {
  icon.value = null;
  color.value = null;
}
</script>

<template>
  <SLPopover v-model:open="open">
    <template #trigger="{ toggle }">
      <cmz-tooltip :content="i18n.t('automation.icon_pick')">
        <button
          type="button"
          class="auto-icon-trigger"
          :class="{ 'is-open': open }"
          :aria-label="i18n.t('automation.icon_pick')"
          :aria-expanded="open"
          @click="toggle"
        >
          <TaskIcon :icon="icon" :color="color" :kind="kind" :size="38" />
        </button>
      </cmz-tooltip>
    </template>

    <div class="auto-icon-panel">
      <div class="auto-icon-colors" role="radiogroup" :aria-label="i18n.t('automation.icon_color')">
        <cmz-tooltip :content="i18n.t('automation.icon_color_auto')">
          <button
            type="button"
            role="radio"
            class="auto-icon-swatch is-auto"
            :class="`is-${kind}`"
            :aria-checked="color === null"
            :aria-label="i18n.t('automation.icon_color_auto')"
            @click="color = null"
          >
            <Check v-if="color === null" :size="12" />
          </button>
        </cmz-tooltip>
        <span class="auto-icon-colors-divider"></span>
        <button
          v-for="[name, value] in ICON_COLORS"
          :key="name"
          type="button"
          role="radio"
          class="auto-icon-swatch"
          :style="{ background: value }"
          :aria-checked="color === name"
          :aria-label="i18n.t(`automation.icon_color_${name}`)"
          :title="i18n.t(`automation.icon_color_${name}`)"
          @click="color = name"
        >
          <Check v-if="color === name" :size="12" />
        </button>
      </div>

      <div ref="groupsRef" class="auto-icon-groups" :style="{ color: strokeColor }">
        <section v-for="group in ICON_GROUPS" :key="group.key" class="auto-icon-group">
          <h4 class="auto-icon-group-title">
            {{ i18n.t(`automation.icon_group_${group.key}`) }}
          </h4>
          <div class="auto-icon-grid">
            <button
              v-for="[name, component] in group.icons"
              :key="name"
              type="button"
              class="auto-icon-option"
              :class="{ 'is-active': currentIcon === name }"
              :aria-pressed="currentIcon === name"
              :aria-label="name"
              @click="icon = name"
            >
              <component :is="component" :size="18" />
            </button>
          </div>
        </section>
      </div>

      <div class="auto-icon-footer">
        <cmz-button
          variant="ghost"
          size="sm"
          :disabled="icon === null && color === null"
          @click="reset"
        >
          {{ i18n.t("automation.icon_reset") }}
        </cmz-button>
      </div>
    </div>
  </SLPopover>
</template>
