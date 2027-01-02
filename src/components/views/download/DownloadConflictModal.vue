<script setup lang="ts">
import { computed } from "vue";
import { i18n } from "@language";
import type { DownloadConflict } from "@api/downloader";

const props = defineProps<{
  /** 冲突种类；为 null 时不显示。 */
  conflict: DownloadConflict | null;
  /** 冲突的保存路径。 */
  path: string;
}>();

const emit = defineEmits<{
  (e: "overwrite"): void;
  (e: "rename"): void;
  (e: "close"): void;
}>();

const title = computed(() =>
  props.conflict === "in_use"
    ? i18n.t("download-file.conflict_in_use_title")
    : i18n.t("download-file.conflict_exists_title"),
);

const description = computed(() =>
  props.conflict === "in_use"
    ? i18n.t("download-file.conflict_in_use_desc", { path: props.path })
    : i18n.t("download-file.conflict_exists_desc", { path: props.path }),
);
</script>

<template>
  <cmz-modal :visible="conflict !== null" :title="title" @close="emit('close')">
    <p class="text-body">{{ description }}</p>
    <template #footer>
      <cmz-button
        v-if="conflict === 'file_exists'"
        variant="solid"
        color="var(--sl-error)"
        @click="emit('overwrite')"
      >
        {{ i18n.t("download-file.conflict_overwrite") }}
      </cmz-button>
      <cmz-button variant="solid" @click="emit('rename')">
        {{ i18n.t("download-file.conflict_rename") }}
      </cmz-button>
      <cmz-button variant="outline" @click="emit('close')">
        {{ i18n.t("download-file.cancel") }}
      </cmz-button>
    </template>
  </cmz-modal>
</template>

<style scoped>
.text-body {
  font-size: 0.875rem;
  color: var(--sl-text-primary);
  line-height: 1.6;
  word-break: break-all;
}
</style>
