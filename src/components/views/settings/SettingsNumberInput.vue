<script setup lang="ts">
// 设置页的数字输入框：有错时把提示写在输入框下面
defineProps<{
  modelValue: string;
  error?: string;
}>();

const emit = defineEmits<{
  (e: "update:modelValue", value: string): void;
}>();
</script>

<template>
  <div class="sl-input-sm sl-number-input">
    <cmz-input
      :model-value="modelValue"
      type="number"
      :invalid="!!error"
      @update:model-value="(v: string) => emit('update:modelValue', v)"
    />
    <span v-if="error" class="sl-number-input-error" role="alert">{{ error }}</span>
  </div>
</template>

<style scoped>
.sl-number-input {
  display: flex;
  flex-direction: column;
  /* 提示比输入框宽时往左伸，不撑开右侧 */
  align-items: flex-end;
  gap: 4px;
}

.sl-number-input > :first-child {
  align-self: stretch;
}

.sl-number-input-error {
  color: var(--sl-error);
  font-size: var(--sl-font-size-xs);
  white-space: nowrap;
}
</style>
