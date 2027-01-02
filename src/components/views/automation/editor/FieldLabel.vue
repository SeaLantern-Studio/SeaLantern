<script setup lang="ts">
import { Info } from "lucide-vue-next";

/** 表单左边的标签。标签只写短名字，需要解释的放进后面 info 图标的提示里。 */
defineProps<{ label: string; tip?: string }>();
</script>

<template>
  <span class="auto-field-label">
    {{ label }}
    <cmz-tooltip v-if="tip" :content="tip" class="auto-label-info">
      <Info :size="14" />
    </cmz-tooltip>
  </span>
</template>
