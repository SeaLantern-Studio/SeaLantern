<script setup lang="ts">
/**
 * 自定义规则的编辑和测试弹窗，结构参考 regex101：
 * 自定义规则的前缀、正文两个正则共用这个弹窗，`part` 决定在哪一段里匹配。
 * 上面是规则，左边是测试区域（默认放这台服务器最近的日志，可以直接改成任何文字，匹配和命名分组以背景高亮显示），右边是匹配结果和常用写法。
 * 测试由后端完成，和执行时用同一个正则引擎、同一套前缀处理。
 * 只盖住内容区（和自动任务的抽屉一样），侧栏和顶栏照常可用。
 */
import { computed, onBeforeUnmount, ref, shallowRef, watch } from "vue";
import { RefreshCw } from "lucide-vue-next";
import type { EditorView } from "@codemirror/view";
import { i18n } from "@language";
import {
  automationApi,
  type AutomationLogFormat,
  type LogPart,
  type PatternTest,
} from "@api/automation";
import { useTaskServer } from "./taskServer";
import SLDialog from "@components/common/SLDialog.vue";
import {
  applyPatternTest,
  createPatternLogEditor,
  replaceText,
  revealLine,
} from "./patternLogEditor";
import { recentServerLines } from "./recentLogs";
import { varToken } from "../actionTree";
import { patternErrorText } from "../automationText";

const props = defineProps<{
  visible: boolean;
  /** 这个正则匹配一行日志的哪一段。 */
  part: LogPart;
  pattern: string;
  logFormat: AutomationLogFormat | null;
}>();

const emit = defineEmits<{
  close: [];
  apply: [pattern: string];
  /** 打开日志格式弹窗（盖在这个弹窗上面）。 */
  editLogFormat: [];
}>();

/** 测试时最多放几行最近的日志。 */
const RECENT_LOG_LINES = 100;
/**
 * 服务器还没有日志时的示例：只有正文，不管这台服务器是什么格式都能测。
 * 服务端日志本身是英文的，只有玩家打的聊天随界面语言。
 */
const sampleLog = () =>
  [
    "Steve joined the game",
    `<Steve> ${i18n.t("automation.pattern_sample_chat")}`,
    "Alex has made the advancement [Stone Age]",
    "Saved the game",
    "Can't keep up! Is the server overloaded? Running 2034ms or 40 ticks behind",
  ].join("\n");
/** 输入停下来多久再测。 */
const TEST_DELAY_MS = 200;
/** 命名分组的颜色种数，超出后循环使用。 */
const GROUP_COLORS = 4;

/** 常用写法：写法和说明。 */
const REFERENCE = [
  { token: "^", key: "start" },
  { token: "$", key: "end" },
  { token: "\\d+", key: "digits" },
  { token: "\\w+", key: "word" },
  { token: "\\S+", key: "non_space" },
  { token: ".*", key: "anything" },
  { token: "(?<name>…)", key: "named" },
  { token: "a|b", key: "either" },
  { token: "\\[ \\( \\.", key: "escape" },
  { token: "(?i)", key: "ignore_case" },
];

const taskServer = useTaskServer();
const draft = ref("");
/** 测试区域的文字，和编辑器双向同步。 */
const testText = ref("");
const loadingLogs = ref(false);
/** 读不到最近的日志（网页版目前没有这个接口）：提示可以自己粘贴。 */
const logsUnavailable = ref(false);
const result = ref<PatternTest | null>(null);
/** `result` 测的是哪段文字，按行拆开。 */
const testedLines = ref<string[]>([]);
let timer: ReturnType<typeof setTimeout> | undefined;
let requestSeq = 0;

/** 读这台服务器最近的输出；没有日志时用示例。 */
/** 读日志的请求编号：关了又很快打开时，前一次晚回来的结果不覆盖这一次的。 */
let logsSeq = 0;

async function loadRecentLogs() {
  const serverId = taskServer.value;
  const seq = ++logsSeq;
  loadingLogs.value = true;
  try {
    const recent = serverId ? await recentServerLines(serverId, RECENT_LOG_LINES) : [];
    if (seq !== logsSeq) return;
    testText.value = recent.length > 0 ? recent.join("\n") : sampleLog();
    logsUnavailable.value = false;
  } catch (error) {
    if (seq !== logsSeq) return;
    console.warn("[automation] failed to load recent logs for pattern test", error);
    testText.value = sampleLog();
    logsUnavailable.value = true;
  } finally {
    if (seq === logsSeq) loadingLogs.value = false;
  }
}

watch(
  () => props.visible,
  (visible) => {
    if (!visible) return;
    draft.value = props.pattern;
    result.value = null;
    testedLines.value = [];
    void reloadLogs();
  },
  { immediate: true },
);

// 改了日志格式，前缀的标法跟着变，重新测一次
watch(
  () => props.logFormat,
  () => void runTest(),
);

/** 读日志期间的改动不触发测试，读完测一次。 */
async function reloadLogs() {
  await loadRecentLogs();
  await runTest();
}

// ---- 测试：输入停下来后交给后端 ----

async function runTest() {
  const serverId = taskServer.value;
  if (!props.visible) return;
  if (!serverId) {
    testedPattern.value = draft.value;
    return;
  }
  const seq = ++requestSeq;
  // 每一行都送去测，结果和编辑器的行一一对应
  const text = testText.value;
  const lines = text.split("\n");
  try {
    const pattern = draft.value;
    const tested = await automationApi.testPattern(serverId, props.part, pattern, lines);
    // 只用最后一次请求的结果
    if (seq !== requestSeq) return;
    result.value = tested;
    testedPattern.value = pattern;
    testedLines.value = lines;
    paint();
  } catch (error) {
    // 测不了时不拦着应用：保存时后端还会检查
    if (seq === requestSeq) testedPattern.value = draft.value;
    console.warn("[automation] pattern test failed", error);
  }
}

watch([draft, testText], () => {
  if (!props.visible || loadingLogs.value) return;
  clearTimeout(timer);
  timer = setTimeout(runTest, TEST_DELAY_MS);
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

/** 把测试结果画到编辑器上。 */
function paint() {
  if (!editor.value) return;
  applyPatternTest(editor.value, testedLines.value.join("\n"), result.value, groupClass);
}

/** 点匹配结果：编辑器滚到那一行的匹配处。 */
function reveal(line: number) {
  if (editor.value) revealLine(editor.value, line);
}

const hasPattern = computed(() => draft.value.trim() !== "");
const hasError = computed(() => !!result.value?.error);
/** 结果对应的正则：改了还没测完（0.2 秒内）时不能应用，免得把写错的正则应用上。 */
const testedPattern = ref<string | null>(null);
const testPending = computed(() => testedPattern.value !== draft.value);

/** 命名分组按在规则里出现的顺序配色（后端按正则引擎认出的分组给）。 */
const groupNames = computed(() => result.value?.groups ?? []);

function groupClass(name: string): string {
  return `is-color-${Math.max(0, groupNames.value.indexOf(name)) % GROUP_COLORS}`;
}

/** 匹配上的行；空行执行时不会出现，不算。 */
const matches = computed(() =>
  (result.value?.lines ?? []).flatMap((line, index) =>
    line.variables && testedLines.value[index]?.trim()
      ? [{ line: index + 1, variables: Object.entries(line.variables) }]
      : [],
  ),
);

function apply() {
  emit("apply", draft.value);
  emit("close");
}
</script>

<template>
  <SLDialog
    :open="visible"
    :title="
      i18n.t('automation.pattern_dialog_title', {
        part: i18n.t(`automation.pattern_part_${part}`),
      })
    "
    width="1120px"
    height="820px"
    scope=".app-content"
    :close-on-mask="false"
    @update:open="(open: boolean) => !open && emit('close')"
  >
    <div class="auto-pattern-dialog">
      <div class="auto-pattern-dialog-rule">
        <cmz-input v-model="draft" class="auto-mono" spellcheck="false" :invalid="hasError" />
        <pre v-if="result?.error" class="auto-pattern-dialog-error">{{
          patternErrorText(result.error)
        }}</pre>
        <p class="auto-hint">{{ i18n.t("automation.pattern_hint") }}</p>
      </div>

      <div class="auto-pattern-dialog-body">
        <section class="auto-pattern-dialog-panel">
          <header class="auto-pattern-dialog-heading">
            <h4>{{ i18n.t("automation.pattern_test_area") }}</h4>
            <cmz-button variant="ghost" size="sm" :disabled="loadingLogs" @click="reloadLogs">
              <RefreshCw :size="14" />
              {{ i18n.t("automation.pattern_reload_logs") }}
            </cmz-button>
          </header>
          <p class="auto-hint">
            {{
              i18n.t(
                logFormat?.status === "unknown"
                  ? `automation.pattern_no_prefix_${part}`
                  : `automation.pattern_legend_${part}`,
              )
            }}
            <button type="button" class="auto-link-btn" @click="emit('editLogFormat')">
              {{ i18n.t("automation.log_format_open") }}
            </button>
          </p>
          <p v-if="logsUnavailable" class="auto-hint">
            {{ i18n.t("automation.recent_logs_unavailable") }}
          </p>
          <div ref="editorHost" class="auto-pattern-dialog-editor"></div>
        </section>

        <aside class="auto-pattern-dialog-side">
          <section class="auto-pattern-dialog-panel auto-pattern-dialog-side-panel">
            <h4>{{ i18n.t("automation.pattern_results") }}</h4>
            <p v-if="!hasPattern || hasError" class="auto-hint">
              {{ i18n.t("automation.pattern_results_empty") }}
            </p>
            <p v-else-if="matches.length === 0" class="auto-hint">
              {{ i18n.t("automation.pattern_test_none") }}
            </p>
            <ul v-else class="auto-pattern-dialog-matches">
              <li v-for="match in matches" :key="match.line">
                <button type="button" class="auto-pattern-dialog-match" @click="reveal(match.line)">
                  <span class="auto-pattern-dialog-number">{{
                    i18n.t("automation.pattern_line_n", { n: match.line })
                  }}</span>
                  <span v-if="match.variables.length === 0" class="auto-hint">
                    {{ i18n.t("automation.pattern_no_groups") }}
                  </span>
                  <span
                    v-for="[name, value] in match.variables"
                    :key="name"
                    class="auto-pattern-dialog-var"
                    ><code>{{ varToken(name) }}</code> {{ value }}</span
                  >
                </button>
              </li>
            </ul>
          </section>

          <section class="auto-pattern-dialog-panel auto-pattern-dialog-side-panel">
            <h4>{{ i18n.t("automation.pattern_reference") }}</h4>
            <dl class="auto-pattern-dialog-reference">
              <template v-for="item in REFERENCE" :key="item.key">
                <dt>{{ item.token }}</dt>
                <dd>{{ i18n.t(`automation.pattern_ref_${item.key}`) }}</dd>
              </template>
            </dl>
          </section>
        </aside>
      </div>
    </div>

    <template #footer>
      <cmz-button variant="outline" @click="emit('close')">
        {{ i18n.t("common.cancel") }}
      </cmz-button>
      <cmz-button :disabled="hasError || testPending" @click="apply">
        {{ i18n.t("automation.pattern_apply") }}
      </cmz-button>
    </template>
  </SLDialog>
</template>
