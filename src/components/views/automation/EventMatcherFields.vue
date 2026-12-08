<script setup lang="ts">
/**
 * 事件匹配条件的表单行：事件触发和「监听」动作共用。
 * 嵌在两列表单网格里（每行 .auto-field）。
 */
import { computed, onMounted, ref, watch } from "vue";
import { FlaskConical } from "lucide-vue-next";
import { i18n } from "@language";
import { automationApi, type AutomationLogFormat, type EventMatcher } from "@api/automation";
import { serverApi } from "@api/server";
import { useServerStore } from "@stores/serverStore";
import { EVENT_GROUPS, EVENT_VARIABLES, PLAYER_EVENTS, eventLabel } from "./automationText";

const STATE_EVENTS = new Set<EventMatcher["event"]>([
  "server_started",
  "server_stopped",
  "server_crashed",
]);

/** 变量在命令里的写法，例如 {player}。 */
const varToken = (name: string) => `{${name}}`;

const props = defineProps<{
  matcher: EventMatcher;
  errors?: Partial<Record<"pattern", string>>;
}>();

const playersText = ref(props.matcher.players.join(", "));
watch(
  () => props.matcher.players,
  (players) => {
    if (players.join(", ") !== playersText.value) playersText.value = players.join(", ");
  },
);
watch(playersText, (text) => {
  props.matcher.players = text
    .split(/[,，\s]+/)
    .map((name) => name.trim())
    .filter(Boolean);
});

const isPlayerEvent = computed(() => PLAYER_EVENTS.includes(props.matcher.event));

const variables = computed(() => {
  if (props.matcher.event !== "custom") return EVENT_VARIABLES[props.matcher.event];
  return [...props.matcher.pattern.matchAll(/\(\?<([A-Za-z_]\w*)>/g)].map((match) => match[1]);
});

// ---- 自定义规则测试：用最近的日志试一下能不能匹配上 ----
/** 测试框最多放几行最近的日志。 */
const RECENT_LOG_LINES = 50;
/** 服务器还没有日志时的示例：只有正文，不管这台服务器是什么格式都能测。 */
const SAMPLE_LOG = [
  "Steve joined the game",
  "<Steve> !在线",
  "Alex has made the advancement [Stone Age]",
  "Saved the game",
  "Can't keep up! Is the server overloaded? Running 2034ms or 40 ticks behind",
].join("\n");

const serverStore = useServerStore();
const testing = ref(false);
const testInput = ref("");
let recentLoaded = false;

// eslint-disable-next-line no-control-regex
const ANSI = /\x1b\[[0-9;?]*[ -/]*[@-~]/g;

function stripAnsi(line: string): string {
  return line.replace(ANSI, "");
}

// ---- 这台服务器的日志格式：决定内置事件能不能用，也决定规则测试怎么去掉前缀 ----
const logFormat = ref<AutomationLogFormat | null>(null);

onMounted(async () => {
  const serverId = serverStore.currentServerId;
  if (!serverId) return;
  try {
    logFormat.value = await automationApi.logFormat(serverId);
  } catch (error) {
    console.warn("[automation] failed to load log format", error);
  }
});

const prefixPattern = computed(() => {
  const prefix = logFormat.value?.prefix;
  if (!prefix) return null;
  try {
    return new RegExp(prefix);
  } catch {
    return null;
  }
});

/** 认不出这台服务器的日志格式时，内置的日志事件不会触发。 */
const formatUnknown = computed(
  () =>
    logFormat.value?.status === "unknown" &&
    !STATE_EVENTS.has(props.matcher.event) &&
    props.matcher.event !== "custom",
);

/** 自定义规则匹配的文字，与后端相同：认得出前缀时是正文，否则是整行（去掉颜色码）。 */
function body(line: string): string {
  const plain = stripAnsi(line).trimEnd();
  const match = prefixPattern.value?.exec(plain);
  return match && match.index === 0 ? plain.slice(match[0].length) : plain;
}

/** 第一次打开测试时填入这台服务器最近的输出，没有时用示例。 */
async function toggleTest() {
  testing.value = !testing.value;
  if (!testing.value || recentLoaded) return;
  recentLoaded = true;
  testInput.value = SAMPLE_LOG;
  const serverId = serverStore.currentServerId;
  if (!serverId) return;
  try {
    const lines = await serverApi.getLogs(serverId, 0, RECENT_LOG_LINES * 4);
    const recent = lines
      .filter((line) => line.source === "server")
      .map((line) => stripAnsi(line.line).trimEnd())
      .filter((line) => body(line))
      .slice(-RECENT_LOG_LINES);
    // 用户已经开始改了就不覆盖
    if (recent.length > 0 && testInput.value === SAMPLE_LOG) testInput.value = recent.join("\n");
  } catch (error) {
    console.warn("[automation] failed to load recent logs for pattern test", error);
  }
}

const testResult = computed(() => {
  if (!testing.value || !props.matcher.pattern.trim()) return null;
  let regex: RegExp;
  try {
    regex = new RegExp(props.matcher.pattern);
  } catch {
    return { error: i18n.t("automation.pattern_invalid"), matches: [] };
  }
  const matches = testInput.value
    .split("\n")
    .filter((line) => line.trim())
    .flatMap((line) => {
      const match = regex.exec(body(line));
      return match ? [{ line, groups: { ...match.groups } }] : [];
    });
  return { error: null, matches };
});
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
      <p v-if="formatUnknown" class="auto-hint">
        {{ i18n.t("automation.log_format_unknown") }}
      </p>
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
      <div class="auto-inline">
        <cmz-input
          v-model="matcher.pattern"
          placeholder="^(?<player>\w+) joined the game"
          class="auto-mono auto-grow"
          :invalid="!!errors?.pattern"
        />
        <cmz-button variant="outline" size="sm" @click="toggleTest">
          <FlaskConical :size="14" />
          {{ i18n.t("automation.pattern_test") }}
        </cmz-button>
      </div>
      <p v-if="errors?.pattern" class="auto-error">{{ errors.pattern }}</p>
      <p class="auto-hint">{{ i18n.t("automation.pattern_hint") }}</p>

      <div v-if="testing" class="auto-pattern-test">
        <span class="auto-hint">{{ i18n.t("automation.pattern_test_input") }}</span>
        <cmz-input v-model="testInput" multiline :rows="5" resize="vertical" class="auto-mono" />
        <template v-if="testResult">
          <p v-if="testResult.error" class="auto-error">{{ testResult.error }}</p>
          <p v-else-if="testResult.matches.length === 0" class="auto-hint">
            {{ i18n.t("automation.pattern_test_none") }}
          </p>
          <ul v-else class="auto-pattern-matches">
            <li v-for="(match, index) in testResult.matches" :key="index">
              <code>{{ match.line }}</code>
              <span v-for="(value, name) in match.groups" :key="name" class="auto-var-chip">
                {{ name }} = {{ value }}
              </span>
            </li>
          </ul>
        </template>
      </div>
    </div>
  </div>

  <div v-if="variables.length > 0" class="auto-field">
    <span class="auto-field-label">{{ i18n.t("automation.field_variables") }}</span>
    <div class="auto-field-control auto-inline auto-wrap">
      <code v-for="name in variables" :key="name" class="auto-var-chip">{{ varToken(name) }}</code>
      <span class="auto-hint">{{ i18n.t("automation.variables_hint") }}</span>
    </div>
  </div>
</template>
