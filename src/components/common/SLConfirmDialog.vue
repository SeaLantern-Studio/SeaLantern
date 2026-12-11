<script setup lang="ts">
import { ref, watch, computed } from "vue";
import { i18n } from "@language";

interface Props {
  visible: boolean;
  title?: string;
  message?: string;
  confirmText?: string;
  cancelText?: string;
  requireInput?: boolean;
  inputPlaceholder?: string;
  expectedInput?: string;
  loading?: boolean;
  dangerous?: boolean;
  /** 确认后操作失败的原因，显示在说明下面，弹窗不关。 */
  error?: string;
}

const props = withDefaults(defineProps<Props>(), {
  title: () => i18n.t("common.confirm_action"),
  message: "",
  confirmText: () => i18n.t("common.confirm"),
  cancelText: () => i18n.t("common.cancel"),
  requireInput: false,
  inputPlaceholder: "",
  expectedInput: "",
  loading: false,
  dangerous: false,
  error: "",
});

const emit = defineEmits<{
  confirm: [];
  cancel: [];
  close: [];
  "update:visible": [value: boolean];
}>();

const inputValue = ref("");
const inputError = ref("");
const inputRef = ref<HTMLInputElement | null>(null);

const isConfirmDisabled = computed(() => {
  if (props.loading) return true;
  if (props.requireInput) {
    return inputValue.value.trim() !== props.expectedInput;
  }
  return false;
});

const confirmBtnColor = computed(() => {
  if (props.dangerous) return "var(--sl-error)";
  return undefined;
});

watch(
  () => props.visible,
  (visible) => {
    if (visible) {
      inputValue.value = "";
      inputError.value = "";
      setTimeout(() => {
        inputRef.value?.focus();
      }, 100);
    }
  },
);

function handleConfirm(): void {
  if (isConfirmDisabled.value) return;
  emit("confirm");
}

function handleCancel(): void {
  emit("cancel");
  emit("close");
}

function handleClose(): void {
  emit("close");
}

function handleKeydown(event: KeyboardEvent): void {
  if (event.key === "Enter" && !isConfirmDisabled.value) {
    handleConfirm();
  }
}
</script>

<template>
  <cmz-modal :visible="visible" :title="title" width="420px" @close="handleClose">
    <div
      class="confirm-content"
      :class="{ 'confirm-content--danger': dangerous }"
      @keydown="handleKeydown"
    >
      <p v-if="message" class="confirm-message" v-html="message"></p>
      <p v-if="error" class="confirm-error">{{ error }}</p>

      <div v-if="requireInput" class="confirm-input-group">
        <cmz-input
          ref="inputRef"
          v-model="inputValue"
          :placeholder="inputPlaceholder"
          @keyup.enter="handleConfirm"
          @keyup.escape="handleCancel"
        />
        <p v-if="inputError" class="confirm-error">{{ inputError }}</p>
      </div>
    </div>

    <template #footer>
      <cmz-button variant="outline" :disabled="loading" @click="handleCancel">
        {{ cancelText }}
      </cmz-button>
      <cmz-button
        variant="solid"
        :color="confirmBtnColor"
        :loading="loading"
        :disabled="isConfirmDisabled"
        @click="handleConfirm"
      >
        {{ confirmText }}
      </cmz-button>
    </template>
  </cmz-modal>
</template>

<style scoped>
.confirm-content {
  padding: var(--sl-space-lg);
}

.confirm-content--danger {
  border-left: 3px solid var(--sl-error);
  margin-left: calc(-1 * var(--sl-space-lg));
  padding-left: calc(var(--sl-space-lg) - 3px);
}

.confirm-message {
  font-size: 0.875rem;
  color: var(--sl-text-secondary);
  line-height: 1.6;
  margin: 0;
}

.confirm-input-group {
  margin-top: var(--sl-space-md);
}

.confirm-error {
  margin-top: var(--sl-space-xs);
  font-size: 0.75rem;
  color: var(--sl-error);
}
</style>
