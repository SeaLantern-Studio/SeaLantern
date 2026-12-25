<script setup lang="ts">
import { ref, watch } from "vue";
import { Settings } from "lucide-vue-next";
import SLPopover from "@components/common/SLPopover.vue";
import SLTooltip from "@components/common/SLTooltip.vue";
import { useFontOptions } from "@composables/useFontOptions";
import type { PartialSettings } from "@api/settings";
import { i18n } from "@language";

const props = defineProps<{
  fontSize: number;
  fontFamily: string;
  letterSpacing: number;
  maxLogLines: number;
  showLineNumber: boolean;
}>();

const emit = defineEmits<{
  (e: "change", partial: PartialSettings): void;
}>();

const MIN_LOG_LINES = 100;

const open = ref(false);
const { fontFamilyOptions, fontsLoading, loadSystemFonts } = useFontOptions();

// 数字框改完（回车或移开焦点）才生效，免得输到一半的数字先把日志裁掉
const letterSpacing = ref("");
const maxLogLines = ref("");

function syncInputs() {
  letterSpacing.value = String(props.letterSpacing);
  maxLogLines.value = String(props.maxLogLines);
}

watch(() => [props.letterSpacing, props.maxLogLines], syncInputs, { immediate: true });

let fontsRequested = false;
watch(open, (value) => {
  if (!value) return;
  syncInputs();
  if (fontsRequested) return;
  fontsRequested = true;
  void loadSystemFonts();
});

function commitLetterSpacing() {
  const value = parseInt(letterSpacing.value);
  if (Number.isNaN(value) || value === props.letterSpacing) return syncInputs();
  emit("change", { console_letter_spacing: value });
}

function commitMaxLogLines() {
  const value = Math.max(MIN_LOG_LINES, parseInt(maxLogLines.value));
  if (Number.isNaN(value) || value === props.maxLogLines) return syncInputs();
  emit("change", { max_log_lines: value });
}
</script>

<template>
  <SLPopover v-model:open="open" align="end">
    <template #trigger="{ toggle }">
      <SLTooltip :content="i18n.t('console.settings')">
        <cmz-button
          variant="ghost"
          size="sm"
          icon-only
          :aria-label="i18n.t('console.settings')"
          :aria-expanded="open"
          @click="toggle"
        >
          <Settings :size="16" />
        </cmz-button>
      </SLTooltip>
    </template>

    <div class="console-settings-panel">
      <span>{{ i18n.t("settings.console_font_size") }}</span>
      <div class="sl-slider-control">
        <input
          type="range"
          class="sl-slider"
          min="12"
          max="24"
          step="1"
          :value="fontSize"
          :aria-label="i18n.t('settings.console_font_size')"
          @input="
            emit('change', {
              console_font_size: Number(($event.target as HTMLInputElement).value),
            })
          "
        />
        <span class="sl-slider-value">{{ fontSize }}px</span>
      </div>

      <span>{{ i18n.t("settings.font_family") }}</span>
      <cmz-select
        :model-value="fontFamily"
        :options="fontFamilyOptions"
        :searchable="true"
        :loading="fontsLoading"
        :preview-font="true"
        :placeholder="i18n.t('settings.search_font')"
        @update:model-value="(value: string) => emit('change', { console_font_family: value })"
      />

      <span>{{ i18n.t("settings.console_letter_spacing") }}</span>
      <cmz-input v-model="letterSpacing" type="number" @change="commitLetterSpacing" />

      <span>{{ i18n.t("settings.max_log_lines") }}</span>
      <cmz-input
        v-model="maxLogLines"
        type="number"
        :min="MIN_LOG_LINES"
        @change="commitMaxLogLines"
      />

      <span>{{ i18n.t("console.show_line_number") }}</span>
      <cmz-switch
        :model-value="showLineNumber"
        :aria-label="i18n.t('console.show_line_number')"
        @update:model-value="
          (value: boolean) => emit('change', { console_show_line_number: value })
        "
      />
    </div>
  </SLPopover>
</template>
