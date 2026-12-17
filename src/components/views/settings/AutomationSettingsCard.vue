<script setup lang="ts">
import SettingsNumberInput from "@components/views/settings/SettingsNumberInput.vue";
import { i18n } from "@language";

defineProps<{
  skipKeep: string;
  skipKeepError?: string;
}>();

const emit = defineEmits<{
  (e: "update:skipKeep", value: string): void;
  (e: "change"): void;
}>();
</script>

<template>
  <cmz-card :title="i18n.t('settings.automation')" :subtitle="i18n.t('settings.automation_desc')">
    <div class="sl-settings-group">
      <div class="settings-entry">
        <div class="settings-entry-info">
          <span class="settings-entry-title">{{ i18n.t("settings.automation_skip_keep") }}</span>
          <span class="settings-entry-desc">{{
            i18n.t("settings.automation_skip_keep_desc")
          }}</span>
        </div>
        <SettingsNumberInput
          :model-value="skipKeep"
          :error="skipKeepError"
          @update:model-value="
            (v: string) => {
              emit('update:skipKeep', v);
              emit('change');
            }
          "
        />
      </div>
    </div>
  </cmz-card>
</template>
