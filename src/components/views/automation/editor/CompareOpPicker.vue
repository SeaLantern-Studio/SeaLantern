<script setup lang="ts">
/**
 * 比较符的选择：按钮上只显示符号（= ≠ > < ≥ ≤），省出地方给两边的输入框；
 * 展开的列表里写全称，例如“≥ 大于等于”。
 */
import { ref } from "vue";
import { i18n } from "@language";
import type { CompareOp } from "@api/automation";
import SLPopover from "@components/common/SLPopover.vue";
import { COMPARE_OPS, compareSymbol } from "../automationText";

const op = defineModel<CompareOp>({ required: true });

const open = ref(false);

function choose(value: CompareOp) {
  op.value = value;
  open.value = false;
}
</script>

<template>
  <SLPopover v-model:open="open">
    <template #trigger="{ toggle }">
      <button
        type="button"
        class="auto-cond-op-btn"
        :class="{ 'is-open': open }"
        :aria-label="i18n.t(`automation.op_${op}`)"
        @click="toggle"
      >
        {{ compareSymbol(op) }}
      </button>
    </template>
    <div class="auto-menu">
      <button
        v-for="item in COMPARE_OPS"
        :key="item"
        type="button"
        class="auto-menu-item"
        :class="{ 'is-active': item === op }"
        @click="choose(item)"
      >
        <span class="auto-cond-op-symbol">{{ compareSymbol(item) }}</span>
        {{ i18n.t(`automation.op_${item}`) }}
      </button>
    </div>
  </SLPopover>
</template>
