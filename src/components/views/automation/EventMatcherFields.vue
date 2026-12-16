<script setup lang="ts">
/**
 * 事件匹配条件的表单行：事件触发和「监听」动作共用。
 * 嵌在两列表单网格里（每行 .auto-field）。
 */
import { computed, onMounted, ref, watch } from "vue";
import { i18n } from "@language";
import {
  LOG_PARTS,
  automationApi,
  type AutomationLogFormat,
  type EventMatcher,
} from "@api/automation";
import { useTaskServer } from "./taskServer";
import { EVENT_GROUPS, PLAYER_EVENTS, eventLabel } from "./automationText";
import { matcherVariables } from "./actionTree";
import RegexMatchField from "./RegexMatchField.vue";
import LogFormatDialog from "./LogFormatDialog.vue";

const STATE_EVENTS = new Set<EventMatcher["event"]>([
  "server_started",
  "server_stopped",
  "server_crashed",
]);

/** 变量在命令里的写法，例如 {player}。 */
const varToken = (name: string) => `{${name}}`;

const props = defineProps<{
  matcher: EventMatcher;
  errors?: Partial<Record<"prefix_pattern" | "body_pattern", string>>;
}>();

/** 输入框里的文字拆成名字列表（逗号、空格都能分隔）。 */
const splitPlayers = (text: string) =>
  text
    .split(/[,，\s]+/)
    .map((name) => name.trim())
    .filter(Boolean);

const playersText = ref(props.matcher.players.join(", "));
// 外面换了名单（打开别的任务、撤销）才改写输入框；和正在输入的文字拆出来一样时不动，
// 否则打 `Steve,A` 会被整串改写成 `Steve, A`、光标跳到末尾
watch(
  () => props.matcher.players,
  (players) => {
    if (splitPlayers(playersText.value).join("\n") !== players.join("\n")) {
      playersText.value = players.join(", ");
    }
  },
);
watch(playersText, (text) => {
  const players = splitPlayers(text);
  if (players.join("\n") !== props.matcher.players.join("\n")) props.matcher.players = players;
});

const isPlayerEvent = computed(() => PLAYER_EVENTS.includes(props.matcher.event));

const variables = computed(() => matcherVariables(props.matcher));

const taskServer = useTaskServer();

// ---- 这台服务器的日志格式：认不出时内置日志事件不会触发 ----
const logFormat = ref<AutomationLogFormat | null>(null);
/** 日志格式弹窗（认不出格式的提示里、自定义规则弹窗里都能打开）。 */
const editingLogFormat = ref(false);

onMounted(async () => {
  const serverId = taskServer.value;
  if (!serverId) return;
  try {
    logFormat.value = await automationApi.logFormat(serverId);
  } catch (error) {
    console.warn("[automation] failed to load log format", error);
  }
});

/** 认不出这台服务器的日志格式时，内置的日志事件不会触发（自定义规则还能按整行匹配）。 */
const formatUnknown = computed(
  () =>
    logFormat.value?.status === "unknown" &&
    !STATE_EVENTS.has(props.matcher.event) &&
    props.matcher.event !== "custom",
);
</script>

<template>
  <div class="auto-field">
    <span class="auto-field-label">{{ i18n.t("automation.field_event") }}</span>
    <div class="auto-field-control">
      <div class="auto-event-groups">
        <div v-for="group in EVENT_GROUPS" :key="group.key" class="auto-event-group">
          <span class="auto-event-group-label">{{
            i18n.t(`automation.event_group_${group.key}`)
          }}</span>
          <div class="auto-event-options">
            <button
              v-for="event in group.events"
              :key="event"
              type="button"
              class="auto-event-option"
              :class="{ 'is-active': matcher.event === event }"
              :aria-pressed="matcher.event === event"
              @click="matcher.event = event"
            >
              {{ eventLabel(event) }}
            </button>
          </div>
        </div>
      </div>
      <p v-if="matcher.event === 'player_advancement'" class="auto-hint">
        {{ i18n.t("automation.advancement_hint") }}
      </p>
      <p
        v-else-if="
          matcher.event.startsWith('server_') &&
          matcher.event !== 'server_ready' &&
          matcher.event !== 'server_lag'
        "
        class="auto-hint"
      >
        {{ i18n.t("automation.state_event_hint") }}
      </p>
    </div>
  </div>

  <!-- 读日志的事件才用得到日志格式；它是整台服务器的设置，弹窗里点保存就生效 -->
  <div v-if="logFormat && !STATE_EVENTS.has(matcher.event)" class="auto-field">
    <span class="auto-field-label is-centered">{{ i18n.t("automation.field_log_format") }}</span>
    <div class="auto-field-control">
      <div class="auto-inline">
        <code v-if="logFormat.prefix" class="auto-prefix-rule">{{ logFormat.prefix }}</code>
        <span v-else>{{ i18n.t("automation.log_format_status_unknown") }}</span>
        <button type="button" class="auto-link-btn" @click="editingLogFormat = true">
          {{ i18n.t("automation.log_format_change") }}
        </button>
      </div>
      <p v-if="formatUnknown" class="auto-hint">{{ i18n.t("automation.log_format_unknown") }}</p>
    </div>
  </div>

  <div v-if="isPlayerEvent" class="auto-field">
    <span class="auto-field-label">{{ i18n.t("automation.field_players") }}</span>
    <div class="auto-field-control">
      <cmz-input
        v-model="playersText"
        :placeholder="i18n.t('automation.field_players_placeholder')"
      />
    </div>
  </div>

  <div v-if="matcher.event === 'player_chat'" class="auto-field">
    <span class="auto-field-label">{{ i18n.t("automation.field_keyword") }}</span>
    <div class="auto-field-control">
      <cmz-input
        v-model="matcher.keyword"
        :placeholder="i18n.t('automation.field_keyword_placeholder')"
      />
    </div>
  </div>

  <div v-if="matcher.event === 'custom'" class="auto-field">
    <span class="auto-field-label">
      {{ i18n.t("automation.field_pattern") }}<span class="auto-required">*</span>
    </span>
    <div class="auto-field-control">
      <div class="auto-regex-grid">
        <RegexMatchField
          v-for="part in LOG_PARTS"
          :key="part"
          v-model="matcher[`${part}_pattern`]"
          :part="part"
          :error="errors?.[`${part}_pattern`]"
          :log-format="logFormat"
          @edit-log-format="editingLogFormat = true"
        />
      </div>
      <p class="auto-hint">{{ i18n.t("automation.pattern_hint") }}</p>
    </div>
  </div>

  <!-- 可用变量不进标签列，免得长译名把整列撑宽 -->
  <div v-if="variables.length > 0" class="auto-field-wide auto-inline auto-wrap">
    <span class="auto-field-label">{{ i18n.t("automation.field_variables") }}</span>
    <code v-for="name in variables" :key="name" class="auto-var-chip">{{ varToken(name) }}</code>
    <span class="auto-hint">{{ i18n.t("automation.variables_hint") }}</span>
  </div>
  <LogFormatDialog
    v-if="taskServer"
    :visible="editingLogFormat"
    :server-id="taskServer"
    @close="editingLogFormat = false"
    @saved="(format: AutomationLogFormat) => (logFormat = format)"
  />
</template>
