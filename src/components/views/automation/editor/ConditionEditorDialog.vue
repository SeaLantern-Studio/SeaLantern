<script setup lang="ts">
/**
 * 条件编辑弹窗（判断、循环的退出条件共用），结构参考匹配规则弹窗：
 * 左边编辑条件，右边是能用的变量（点一下插入到光标处）和写法说明。
 *
 * 两种编辑方式，标题栏上切换，记住上次用的：
 * - 可视化：条件树，组里可以再放组；
 * - 表达式：`&&`、`||`、括号的写法，和条件树互相翻译（翻译和格式化都在后端）。
 *   写错时不能切回可视化、也不能应用，指出第几行第几列。
 *
 * 改的是一份副本，点“应用”才写回去。规则的检查在后端，保存时提示。
 */
import { computed, nextTick, ref, watch } from "vue";
import { i18n } from "@language";
import { automationApi, type Condition, type ConditionGroup } from "@api/automation";
import SLDialog from "@components/common/SLDialog.vue";
import ConditionGroupEditor from "./ConditionGroupEditor.vue";
import { varToken } from "../actionTree";
import { COMPARE_OPS, serviceErrorText } from "../automationText";

const props = defineProps<{
  visible: boolean;
  group: ConditionGroup;
  /** 这一步能用的变量。 */
  variables: string[];
}>();

const emit = defineEmits<{
  close: [];
  apply: [group: ConditionGroup];
}>();

type Mode = "visual" | "text";

/** 上次用的编辑方式记在这台电脑上。 */
const MODE_KEY = "sealantern_automation_condition_mode";

/** 写法说明：一行一个写法，右边是它的意思。 */
interface ReferenceItem {
  token: string;
  /** 说明的文字键。 */
  label: string;
}

const VALUE_REFERENCE: ReferenceItem[] = [
  { token: "{name}", label: "automation.condition_ref_variable" },
  { token: "{= {n} * 2}", label: "automation.condition_ref_expression" },
  { token: "+ - * / %", label: "automation.condition_ref_operators" },
  { token: "floor()", label: "automation.condition_ref_floor" },
  { token: "round()", label: "automation.condition_ref_round" },
  { token: "ceil()", label: "automation.condition_ref_ceil" },
];

/** 比较符：可视化用 = ≠ ≥ ≤，表达式用 == != >= <=，意思一样。 */
const compareReference = (symbols: string[]): ReferenceItem[] =>
  COMPARE_OPS.map((op, index) => ({ token: symbols[index], label: `automation.op_${op}` }));

const VISUAL_REFERENCE = [...compareReference(["=", "≠", ">", "<", "≥", "≤"]), ...VALUE_REFERENCE];
const TEXT_REFERENCE = [
  { token: "&&", label: "automation.condition_ref_and" },
  { token: "||", label: "automation.condition_ref_or" },
  { token: "( … )", label: "automation.condition_ref_group" },
  ...compareReference(["==", "!=", ">", "<", ">=", "<="]),
  { token: '"Steve Jobs"', label: "automation.condition_ref_quote" },
  ...VALUE_REFERENCE,
];

/** 深拷贝：传进来的是响应式对象，structuredClone 不认。 */
const copy = (group: ConditionGroup): ConditionGroup => JSON.parse(JSON.stringify(group));

const mode = ref<Mode>(localStorage.getItem(MODE_KEY) === "text" ? "text" : "visual");
const draft = ref<ConditionGroup>(copy(props.group));
const text = ref("");
/** 表达式写错的地方（已翻译）。 */
const textError = ref("");
/** 正在找后端翻译，期间不能再切换或应用。 */
const busy = ref(false);

const modeTabs = computed(() => [
  { key: "visual", label: i18n.t("automation.condition_mode_visual") },
  { key: "text", label: i18n.t("automation.condition_mode_text") },
]);

const reference = computed(() => (mode.value === "text" ? TEXT_REFERENCE : VISUAL_REFERENCE));

/** 调后端转换失败（不是表达式写错）时的提示。 */
function serviceFailed(error: unknown) {
  textError.value = i18n.t("automation.condition_convert_failed", {
    error: serviceErrorText(error),
  });
}

/** 每次打开递增：上一次打开时发出的转换晚回来，不能写进这一次。 */
let openToken = 0;

watch(
  () => props.visible,
  async (visible) => {
    if (!visible) return;
    const token = ++openToken;
    draft.value = copy(props.group);
    // 先清空：转换结果回来之前，不能留着上次（可能是取消掉的）文字被点“应用”
    text.value = "";
    textError.value = "";
    if (mode.value !== "text") return;
    busy.value = true;
    try {
      const formatted = await automationApi.formatCondition(draft.value);
      if (token === openToken) text.value = formatted;
    } catch (error) {
      if (token === openToken) {
        // 转不成文字（比如网页端断网）：退回可视化方式，不然只剩一个空的表达式框，
        // 切回可视化、应用都要后端解析，什么都做不了。可视化编辑和应用都不用后端。
        // 只是这一次退回，记住的方式不改
        mode.value = "visual";
        serviceFailed(error);
      }
    } finally {
      if (token === openToken) busy.value = false;
    }
  },
);

/** 解析表达式；写错或解析失败时记下错误，返回 null。 */
async function parseText(): Promise<ConditionGroup | null> {
  let result;
  try {
    result = await automationApi.parseCondition(text.value);
  } catch (error) {
    serviceFailed(error);
    return null;
  }
  if (result.error) {
    const { line, column, message } = result.error;
    textError.value = i18n.t("automation.condition_text_error", {
      line,
      column,
      reason: i18n.t(`automation.condition_text_${message.code}`, message.params),
    });
    return null;
  }
  textError.value = "";
  return result.condition;
}

async function switchMode(next: Mode) {
  if (next === mode.value || busy.value) return;
  busy.value = true;
  try {
    if (next === "text") {
      try {
        text.value = await automationApi.formatCondition(draft.value);
        textError.value = "";
      } catch (error) {
        serviceFailed(error);
        return;
      }
    } else {
      const parsed = await parseText();
      if (!parsed) return;
      draft.value = parsed;
    }
    mode.value = next;
    localStorage.setItem(MODE_KEY, next);
  } finally {
    busy.value = false;
  }
}

// 改了表达式，之前的错误提示就不准了
watch(text, () => (textError.value = ""));

/** 上一次拿到焦点的输入框：点变量时插到这里（还没点过输入框时不插）。 */
let target: { condition: Condition; side: "left" | "right"; input: HTMLInputElement } | null = null;
const textBox = ref<HTMLElement>();

function onFocusField(condition: Condition, side: "left" | "right", input: HTMLInputElement) {
  target = { condition, side, input };
}

async function insertVariable(name: string) {
  const token = varToken(name);
  if (mode.value === "text") {
    const textarea = textBox.value?.querySelector("textarea");
    const start = textarea?.selectionStart ?? text.value.length;
    const end = textarea?.selectionEnd ?? text.value.length;
    text.value = text.value.slice(0, start) + token + text.value.slice(end);
    await nextTick();
    textarea?.focus();
    textarea?.setSelectionRange(start + token.length, start + token.length);
    return;
  }
  if (!target || !target.input.isConnected) return;
  const { condition, side, input } = target;
  const value = condition[side];
  const start = input.selectionStart ?? value.length;
  const end = input.selectionEnd ?? value.length;
  condition[side] = value.slice(0, start) + token + value.slice(end);
  await nextTick();
  input.focus();
  input.setSelectionRange(start + token.length, start + token.length);
}

async function apply() {
  if (busy.value) return;
  let result: ConditionGroup | null = draft.value;
  if (mode.value === "text") {
    busy.value = true;
    try {
      result = await parseText();
    } finally {
      busy.value = false;
    }
    if (!result) return;
  }
  emit("apply", copy(result));
  emit("close");
}
</script>

<template>
  <SLDialog
    :open="visible"
    :title="i18n.t('automation.condition_dialog_title')"
    width="980px"
    height="680px"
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
        @update:model-value="switchMode($event === 'text' ? 'text' : 'visual')"
      />
    </template>

    <div class="auto-cond-dialog">
      <section class="auto-pattern-dialog-panel auto-cond-dialog-main">
        <ConditionGroupEditor
          v-if="mode === 'visual'"
          :group="draft"
          root
          @focus-field="onFocusField"
        />
        <div v-else ref="textBox" class="auto-cond-text">
          <cmz-input
            v-model="text"
            multiline
            resize="none"
            class="auto-mono auto-cond-text-input"
            spellcheck="false"
            :invalid="!!textError"
          />
          <p v-if="textError" class="auto-error">{{ textError }}</p>
        </div>
        <!-- 切到表达式时转换失败：还停在可视化编辑，提示也显示在这里 -->
        <p v-if="mode === 'visual' && textError" class="auto-error">{{ textError }}</p>
      </section>

      <aside class="auto-pattern-dialog-side">
        <section class="auto-pattern-dialog-panel auto-pattern-dialog-side-panel">
          <h4>{{ i18n.t("automation.field_variables") }}</h4>
          <p v-if="variables.length === 0" class="auto-hint">
            {{ i18n.t("automation.condition_no_variables") }}
          </p>
          <template v-else>
            <div class="auto-inline auto-wrap">
              <button
                v-for="name in variables"
                :key="name"
                type="button"
                class="auto-var-chip is-button"
                @mousedown.prevent
                @click="insertVariable(name)"
              >
                {{ varToken(name) }}
              </button>
            </div>
            <p class="auto-hint">{{ i18n.t("automation.condition_variables_hint") }}</p>
          </template>
        </section>

        <section class="auto-pattern-dialog-panel auto-pattern-dialog-side-panel">
          <h4>{{ i18n.t("automation.condition_reference") }}</h4>
          <dl class="auto-pattern-dialog-reference">
            <template v-for="item in reference" :key="item.token">
              <dt>{{ item.token }}</dt>
              <dd>{{ i18n.t(item.label) }}</dd>
            </template>
          </dl>
          <p class="auto-hint">{{ i18n.t("automation.condition_ref_compare_note") }}</p>
        </section>
      </aside>
    </div>

    <template #footer>
      <cmz-button variant="outline" @click="emit('close')">
        {{ i18n.t("common.cancel") }}
      </cmz-button>
      <cmz-button :disabled="busy" @click="apply">
        {{ i18n.t("automation.condition_apply") }}
      </cmz-button>
    </template>
  </SLDialog>
</template>
