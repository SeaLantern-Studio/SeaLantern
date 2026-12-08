<script setup lang="ts">
/**
 * 事件匹配条件的表单行：事件触发和「监听」动作共用。
 * 嵌在两列表单网格里（每行 .auto-field）。
 */
import { computed, onMounted, ref, watch } from "vue";
import { FlaskConical } from "lucide-vue-next";
import { i18n } from "@language";
import { automationApi, type AutomationLogFormat, type EventMatcher } from "@api/automation";
import { useServerStore } from "@stores/serverStore";
import { EVENT_GROUPS, EVENT_VARIABLES, PLAYER_EVENTS, eventLabel } from "./automationText";
import PatternEditorDialog from "./PatternEditorDialog.vue";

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
  return [...props.matcher.pattern.matchAll(/\(\?P?<([A-Za-z_]\w*)>/g)].map((match) => match[1]);
});

const serverStore = useServerStore();

// ---- 这台服务器的日志格式：认不出时内置日志事件不会触发 ----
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

/** 认不出这台服务器的日志格式时，内置的日志事件不会触发。 */
const formatUnknown = computed(
  () =>
    logFormat.value?.status === "unknown" &&
    !STATE_EVENTS.has(props.matcher.event) &&
    props.matcher.event !== "custom",
);

// ---- 自定义规则在弹窗里编辑和测试 ----
const editingPattern = ref(false);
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
        <cmz-button variant="outline" size="sm" @click="editingPattern = true">
          <FlaskConical :size="14" />
          {{ i18n.t("automation.pattern_edit") }}
        </cmz-button>
      </div>
      <p v-if="errors?.pattern" class="auto-error">{{ errors.pattern }}</p>
      <p class="auto-hint">{{ i18n.t("automation.pattern_hint") }}</p>
      <PatternEditorDialog
        :visible="editingPattern"
        :pattern="matcher.pattern"
        :log-format="logFormat"
        @close="editingPattern = false"
        @apply="(pattern: string) => (matcher.pattern = pattern)"
      />
    </div>
  </div>

  <div v-if="variables.length > 0" class="auto-field">
    <span class="auto-field-label is-centered">{{ i18n.t("automation.field_variables") }}</span>
    <div class="auto-field-control auto-inline auto-wrap">
      <code v-for="name in variables" :key="name" class="auto-var-chip">{{ varToken(name) }}</code>
      <span class="auto-hint">{{ i18n.t("automation.variables_hint") }}</span>
    </div>
  </div>
</template>
