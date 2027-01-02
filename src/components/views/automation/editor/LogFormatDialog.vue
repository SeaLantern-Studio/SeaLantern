<script setup lang="ts">
import { patternErrorText, serviceErrorText } from "../automationText";
/**
 * 一台服务器的前缀规则（界面上叫“前缀规则”）：自动识别，或者手动填写前缀的正则。
 * 弹窗里不放说明文字，只让用户知道这里是改日志前缀匹配的（用户要求）。
 *
 * 自动任务靠前缀把每行日志分成前缀和正文，内置日志事件、自定义规则、等待启动完成都只看正文。
 * 自动识别是先按核心类型的内置格式、服务器启动完成后发一次 `list` 校准；识别不对时让用户自己填。
 * 下面的测试区域和自定义规则弹窗的一样（同一个编辑器），默认放这台服务器最近的日志，可以直接改；
 * 标出每行认成前缀的部分，前缀对不上的行标黄（内置事件不会触发）。
 * 测试和保存时的检查都在后端，和执行时用同一个正则引擎。
 */
import { computed, onBeforeUnmount, ref, shallowRef, watch } from "vue";
import type { EditorView } from "@codemirror/view";
import { RefreshCw } from "lucide-vue-next";
import { useToast } from "cmzya-modern-ui";
import { i18n } from "@language";
import { automationApi, type AutomationLogFormat, type PatternTest } from "@api/automation";
import SLDialog from "@components/common/SLDialog.vue";
import { recentServerLines } from "./recentLogs";
import { applyPatternTest, createPatternLogEditor, replaceText } from "./patternLogEditor";

const props = defineProps<{
  visible: boolean;
  serverId: string;
}>();

const emit = defineEmits<{
  close: [];
  saved: [format: AutomationLogFormat];
}>();

type Mode = "auto" | "manual";

/** 最多试几行最近的日志。 */
const RECENT_LOG_LINES = 50;
/** 输入停下来多久再试。 */
const TEST_DELAY_MS = 200;

const toast = useToast();

const current = ref<AutomationLogFormat | null>(null);
const mode = ref<Mode>("auto");
const draft = ref("");
/** 测试区域的文字，和编辑器双向同步。 */
const testText = ref("");
/** `result` 测的是哪段文字。 */
const testedText = ref("");
const loadingLogs = ref(false);
/** 读不到最近的日志（网页版目前没有这个接口）：提示可以自己粘贴。 */
const logsUnavailable = ref(false);
const result = ref<PatternTest | null>(null);
const saving = ref(false);
let timer: ReturnType<typeof setTimeout> | undefined;
let requestSeq = 0;

const modeTabs = computed(() => [
  { key: "auto", label: i18n.t("automation.log_format_mode_auto") },
  { key: "manual", label: i18n.t("automation.log_format_mode_manual") },
]);

/** 现在用的是手动填的，又切到了自动：保存后才改回自动识别。 */
const pendingAuto = computed(() => mode.value === "auto" && current.value?.status === "manual");

/** 自动识别的规则（手动填了时是后端给的、切回自动后会用的那个）；认不出时为空。 */
const autoPrefix = computed(() => current.value?.auto_prefix ?? null);

/** 拿来试的前缀：手动时是正在填的，自动时是自动识别的。 */
const testedPrefix = computed(() =>
  mode.value === "manual" ? draft.value : (autoPrefix.value ?? ""),
);

/** 切到手动时，手动框还空着就填上自动识别的规则，方便在它的基础上改；填过的不覆盖。 */
function switchMode(next: Mode) {
  if (next === "manual" && !draft.value.trim() && autoPrefix.value) draft.value = autoPrefix.value;
  mode.value = next;
}

/** 结果对应的前缀：改了还没测完时不能保存，免得把写错的前缀存上。 */
const resultPrefix = ref<string | null>(null);
const canSave = computed(
  () =>
    !saving.value &&
    current.value !== null &&
    (mode.value === "auto" ||
      (draft.value.trim() !== "" &&
        resultPrefix.value === testedPrefix.value &&
        !result.value?.error)),
);

watch(
  () => props.visible,
  async (visible) => {
    if (!visible) return;
    current.value = null;
    result.value = null;
    try {
      const format = await automationApi.logFormat(props.serverId);
      current.value = format;
      mode.value = format.status === "manual" ? "manual" : "auto";
      draft.value = format.status === "manual" ? (format.prefix ?? "") : "";
    } catch (error) {
      toast.error(i18n.t("automation.log_format_load_failed", { error: serviceErrorText(error) }));
      emit("close");
      return;
    }
    await reloadLogs();
  },
  { immediate: true },
);

async function reloadLogs() {
  loadingLogs.value = true;
  try {
    testText.value = (await recentServerLines(props.serverId, RECENT_LOG_LINES)).join("\n");
    logsUnavailable.value = false;
  } catch (error) {
    console.warn("[automation] failed to load recent logs for log prefix test", error);
    logsUnavailable.value = true;
  } finally {
    loadingLogs.value = false;
  }
  await runTest();
}

async function runTest() {
  const seq = ++requestSeq;
  const prefix = testedPrefix.value;
  const text = testText.value;
  if (!prefix.trim()) {
    result.value = null;
    testedText.value = text;
    paint();
    return;
  }
  try {
    const tested = await automationApi.testLogPrefix(prefix, text.split("\n"));
    // 只用最后一次请求的结果
    if (seq !== requestSeq) return;
    result.value = tested;
    resultPrefix.value = prefix;
    testedText.value = text;
    paint();
  } catch (error) {
    // 测不了时不拦着保存：后端保存时还会检查
    if (seq === requestSeq) resultPrefix.value = prefix;
    console.warn("[automation] log prefix test failed", error);
  }
}

watch([testedPrefix, testText], () => {
  if (loadingLogs.value) return;
  clearTimeout(timer);
  timer = setTimeout(() => void runTest(), TEST_DELAY_MS);
});

onBeforeUnmount(() => clearTimeout(timer));

// ---- 测试区域编辑器：弹窗打开时建，关掉时销毁 ----

const editorHost = ref<HTMLElement>();
const editor = shallowRef<EditorView>();

watch(editorHost, (host) => {
  editor.value?.destroy();
  editor.value = host
    ? createPatternLogEditor(host, testText.value, (text) => (testText.value = text))
    : undefined;
  paint();
});

watch(testText, (text) => {
  if (editor.value) replaceText(editor.value, text);
});

onBeforeUnmount(() => editor.value?.destroy());

/** 把测试结果画到编辑器上：前缀高亮，没有前缀的行标黄。 */
function paint() {
  if (!editor.value) return;
  applyPatternTest(editor.value, testedText.value, result.value, () => "", testing.value);
}

const testing = computed(() => result.value !== null && !result.value.error);

const statusText = computed(() =>
  i18n.t(`automation.log_format_status_${current.value?.auto_status ?? "unknown"}`),
);

async function save() {
  if (!canSave.value) return;
  saving.value = true;
  try {
    const format = await automationApi.setLogPrefix(
      props.serverId,
      mode.value === "manual" ? draft.value : null,
    );
    toast.success(i18n.t("automation.log_format_saved"));
    emit("saved", format);
    emit("close");
  } catch (error) {
    toast.error(i18n.t("automation.log_format_save_failed", { error: serviceErrorText(error) }));
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <SLDialog
    :open="visible"
    :title="i18n.t('automation.log_format_title')"
    width="860px"
    height="620px"
    scope=".app-content"
    :close-on-mask="false"
    @update:open="(open: boolean) => !open && emit('close')"
  >
    <template #headerTools>
      <cmz-tab-bar
        :model-value="mode"
        :tabs="modeTabs"
        class="auto-fit"
        :level="2"
        @update:model-value="switchMode($event === 'manual' ? 'manual' : 'auto')"
      />
    </template>

    <div class="auto-log-format">
      <div v-if="mode === 'auto'" class="auto-log-format-current">
        <span>{{
          pendingAuto
            ? i18n.t("automation.log_format_auto_after_save", { status: statusText })
            : statusText
        }}</span>
        <code v-if="autoPrefix" class="auto-mono">{{ autoPrefix }}</code>
      </div>

      <div v-else class="auto-pattern-dialog-rule">
        <cmz-input
          v-model="draft"
          class="auto-mono"
          spellcheck="false"
          :placeholder="i18n.t('automation.log_format_placeholder')"
          :invalid="!!result?.error"
        />
        <pre v-if="result?.error" class="auto-pattern-dialog-error">{{
          patternErrorText(result.error)
        }}</pre>
      </div>

      <section class="auto-pattern-dialog-panel auto-log-format-test">
        <header class="auto-pattern-dialog-heading">
          <h4>{{ i18n.t("automation.pattern_test_area") }}</h4>
          <cmz-button variant="ghost" size="sm" :disabled="loadingLogs" @click="reloadLogs">
            <RefreshCw :size="14" />
            {{ i18n.t("automation.pattern_reload_logs") }}
          </cmz-button>
        </header>
        <p v-if="testing" class="auto-hint">{{ i18n.t("automation.log_format_test_legend") }}</p>
        <p v-else-if="mode === 'manual'" class="auto-hint">
          {{ i18n.t("automation.log_format_test_idle") }}
        </p>
        <p v-if="logsUnavailable" class="auto-hint">
          {{ i18n.t("automation.recent_logs_unavailable") }}
        </p>
        <div ref="editorHost" class="auto-pattern-dialog-editor auto-log-format-editor"></div>
      </section>
    </div>

    <template #footer>
      <cmz-button variant="outline" @click="emit('close')">
        {{ i18n.t("common.cancel") }}
      </cmz-button>
      <cmz-button :disabled="!canSave" @click="save">
        {{ i18n.t("common.save") }}
      </cmz-button>
    </template>
  </SLDialog>
</template>
