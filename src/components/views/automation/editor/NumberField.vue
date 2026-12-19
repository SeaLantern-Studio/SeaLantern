<script setup lang="ts">
/**
 * 整数输入框。敲的内容先留在框里：是整数就写回，不限制范围；空着或不是整数时不写回，
 * 离开输入框时恢复成当前的值。
 *
 * 不在输入时限制范围：输入框每敲一个字就通知一次，这时限制的话，最小值是 10 的框
 * 敲下“3”就变成 10，30 根本输不进去。范围由后端检查（规则只在后端一份），保存时提示。
 */
import { ref, watch } from "vue";

const value = defineModel<number>({ required: true });

/** 后端存成 u32，超出的写回去整个任务都传不过去。 */
const U32_MAX = 4_294_967_295;

const text = ref(String(value.value));

watch(value, (next) => {
  if (Number(text.value.trim()) !== next) text.value = String(next);
});

function onInput(next: string) {
  text.value = next;
  const trimmed = next.trim();
  if (/^\d+$/.test(trimmed) && Number(trimmed) <= U32_MAX) value.value = Number(trimmed);
}
</script>

<template>
  <cmz-input
    :model-value="text"
    type="number"
    class="auto-input-number"
    @update:model-value="onInput"
    @focusout="text = String(value)"
  />
</template>
