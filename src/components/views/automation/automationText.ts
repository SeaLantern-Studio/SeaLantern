import type { Component } from "vue";
import {
  Archive,
  Bell,
  CircleStop,
  Clock3,
  Ear,
  Flag,
  LogOut,
  Play,
  Redo2,
  Repeat,
  RotateCcw,
  Split,
  SquareTerminal,
  Variable,
  Video,
  VideoOff,
} from "lucide-vue-next";
import { i18n } from "@language";
import type {
  AutomationAction,
  AutomationActionKind,
  AutomationEventKind,
  AutomationTrigger,
  CompareOp,
  Condition,
  ConditionGroup,
  EventMatcher,
  RunMessage,
  SkippedTrigger,
} from "@api/automation";
import { LOG_PARTS } from "@api/automation";
import { parseExpression } from "@components/views/automation/cronSchedule";
import { describeSchedule, scheduleTimeZone, zoneLabel } from "./scheduleText";

/** 事件分组：编辑器的事件选择和筛选菜单共用。 */
export const EVENT_GROUPS: { key: string; events: AutomationEventKind[] }[] = [
  {
    key: "player",
    events: ["player_join", "player_leave", "player_login", "player_chat", "player_advancement"],
  },
  {
    key: "server",
    events: ["server_ready", "server_started", "server_stopped", "server_crashed", "server_lag"],
  },
  { key: "custom", events: ["custom"] },
];

export const PLAYER_EVENTS: AutomationEventKind[] = EVENT_GROUPS[0].events;

export function eventLabel(event: AutomationEventKind): string {
  return i18n.t(`automation.event_${event}`);
}

/** 事件匹配条件的描述，例如「玩家聊天，包含「!在线」」。 */
function describeMatcher(matcher: EventMatcher): string {
  if (matcher.event === "custom") {
    const parts = LOG_PARTS.filter((part) => matcher[`${part}_pattern`].trim()).map((part) =>
      i18n.t("automation.matcher_custom_part", {
        part: i18n.t(`automation.pattern_part_${part}`),
        pattern: matcher[`${part}_pattern`].trim(),
      }),
    );
    return i18n.t("automation.matcher_custom", {
      parts: parts.join(i18n.t("automation.matcher_custom_separator")),
    });
  }
  let text = eventLabel(matcher.event);
  if (matcher.event === "player_chat" && matcher.keyword) {
    text = i18n.t("automation.matcher_keyword", { event: text, keyword: matcher.keyword });
  }
  if (PLAYER_EVENTS.includes(matcher.event) && matcher.players.length > 0) {
    text = i18n.t("automation.matcher_players", {
      event: text,
      players: listText(matcher.players),
    });
  }
  return text;
}

/**
 * 触发方式的一句话说明。`timeZone` 是后端的时区：和浏览器不同时（网页端），定时的说明后面
 * 注明按哪里的时间，免得把「每天 04:00」当成浏览器这边的 4 点。
 */
export function describeTrigger(trigger: AutomationTrigger, timeZone?: string | null): string {
  if (trigger.kind !== "schedule") return describeMatcher(trigger);
  const text = describeSchedule(parseExpression(trigger.cron_expression));
  const zone = scheduleTimeZone(timeZone);
  return zone
    ? i18n.t("automation.schedule_in_zone", { text, zone: zoneLabel(undefined, zone) })
    : text;
}

export const ACTION_ICONS: Record<AutomationActionKind, Component> = {
  command: SquareTerminal,
  wait: Clock3,
  start: Play,
  stop: CircleStop,
  restart: RotateCcw,
  backup: Archive,
  notify: Bell,
  listen: Ear,
  record_start: Video,
  record_stop: VideoOff,
  end: Flag,
  if: Split,
  loop: Repeat,
  set_variable: Variable,
  break: LogOut,
  continue: Redo2,
};

/** 「添加步骤」面板里的分组和顺序，各组并排显示。 */
export const ACTION_GROUPS: { key: string; kinds: AutomationActionKind[] }[] = [
  { key: "server", kinds: ["start", "stop", "restart", "command", "backup"] },
  { key: "flow", kinds: ["wait", "listen", "if", "loop", "break", "continue", "end"] },
  { key: "data", kinds: ["set_variable", "record_start", "record_stop", "notify"] },
];

/** 所有动作，按上面分组的顺序（筛选菜单等用）。 */
export const ACTION_KINDS: AutomationActionKind[] = ACTION_GROUPS.flatMap((group) => group.kinds);

export function actionKindLabel(kind: AutomationActionKind): string {
  return i18n.t(`automation.action_${kind}`);
}

/** 一句话描述某个动作，用于步骤列表和任务卡片。 */
export function describeAction(action: AutomationAction): string {
  switch (action.kind) {
    case "command": {
      // 只显示第一条，多行时补省略号；超长的部分交给样式截断
      const lines = action.text.split("\n").filter((line) => line.trim());
      if (lines.length === 0) return i18n.t("automation.action_command_empty");
      return lines.length === 1 ? lines[0] : `${lines[0]}…`;
    }
    case "wait":
      return i18n.t("automation.wait_seconds", { n: action.seconds });
    case "start":
    case "restart":
      return action.wait_ready ? i18n.t("automation.wait_ready_on") : "";
    case "stop":
      return action.force_after_seconds
        ? i18n.t("automation.force_after", { n: action.force_after_seconds })
        : "";
    case "backup":
      return listText(action.contents.map((item) => i18n.t(`automation.backup_${item}`)));
    case "notify":
      return action.title;
    case "listen":
      return i18n.t("automation.listen_summary", {
        n: action.timeout_seconds,
        what: describeMatcher(action.matcher),
      });
    case "end":
      return i18n.t(action.success ? "automation.end_success" : "automation.end_failure");
    case "if":
      return describeConditions(action.condition);
    case "loop":
      return action.exit
        ? i18n.t("automation.loop_summary_exit", {
            times: action.times,
            condition: describeConditions(action.exit.condition),
          })
        : i18n.t("automation.loop_summary", { times: action.times });
    case "set_variable":
      return action.name ? `${action.name} = ${action.value}` : "";
    default:
      return "";
  }
}

export const COMPARE_OPS: CompareOp[] = ["eq", "ne", "gt", "lt", "ge", "le"];

/** 比较符的写法：=、≠、>、<、≥、≤。 */
export function compareSymbol(op: CompareOp): string {
  return { eq: "=", ne: "≠", gt: ">", lt: "<", ge: "≥", le: "≤" }[op];
}

/** 一个条件，例如「{n} > 3」；两边原样显示，空的显示成“空”。 */
export function describeCondition(condition: Pick<Condition, "left" | "op" | "right">): string {
  const side = (text: string) => (text === "" ? i18n.t("automation.condition_empty") : text);
  return `${side(condition.left)} ${compareSymbol(condition.op)} ${side(condition.right)}`;
}

/** 一组条件，例如「{n} > 3 且（{player} = Steve 或 {player} = Alex）」。子组加括号。 */
export function describeConditions(group: ConditionGroup): string {
  const joiner = i18n.t(group.join === "all" ? "automation.join_and" : "automation.join_or");
  return group.items
    .map((item) =>
      item.kind === "condition"
        ? describeCondition(item)
        : i18n.t("automation.condition_group_wrap", { inner: describeConditions(item) }),
    )
    .join(` ${joiner} `);
}

/** 没执行的那次是什么触发的：手动、定时，或事件带的内容（玩家名、聊天内容等）。 */
export function skippedTrigger(item: SkippedTrigger): string {
  if (item.trigger.kind === "manual") return i18n.t("automation.detail_manual");
  if (item.trigger.kind === "schedule") return i18n.t("automation.skip_trigger_schedule");
  return valuesText(Object.values(item.trigger.variables));
}

/** 并列的几项（玩家名、备份内容、检查结果）连成一串，分隔符随界面语言（中文用顿号）。 */
export function listText(items: string[]): string {
  return items.join(i18n.t("automation.list_separator"));
}

/** 事件带的几个值（玩家名、聊天内容）连成一串，分隔符随界面语言。 */
export function valuesText(items: string[]): string {
  return items.join(i18n.t("automation.value_separator"));
}

/** 「标签：内容」，冒号随界面语言。 */
export function labelValue(label: string, value: string): string {
  return i18n.t("automation.label_value", { label, value });
}

/** 自动任务接口的错误代码，和后端英文说明的对应（网页端收到的是说明）。 */
const SERVICE_ERRORS: [code: string, display: string][] = [
  ["task_not_found", "automation task not found"],
  ["server_not_found", "server not found"],
  ["invalid_input", "invalid automation task"],
  ["task_running", "automation task is running"],
  ["queue_full", "automation task queue is full"],
  ["once_passed", "one-time schedule is in the past"],
  ["storage_failed", "automation storage failed"],
  ["file_changed", "automation task file was changed outside the app"],
  ["not_cancellable", "the last step cannot be stopped midway"],
  ["file_invalid", "the automation task file has errors"],
  ["task_too_large", "the automation task file would exceed the size limit"],
  ["server_restoring", "the server is restoring a backup"],
  ["record_failed", "the run could not be recorded, so it did not run"],
  ["already_started", "the queued run has already started"],
];

/** 正则写错的说明（规则测试区、前缀测试区用），和保存时的检查是同一套文字。 */
export function patternErrorText(error: RunMessage): string {
  return i18n.t(`automation.error_${error.code}`, error.params);
}

/** 认得出的接口错误代码；认不出时为空（桌面端是代码，网页端是英文说明，两种都认）。 */
export function serviceErrorCode(error: unknown): string | null {
  const text = String(error)
    .replace(/^Error:\s*/, "")
    .trim();
  return SERVICE_ERRORS.find(([code, display]) => text === code || text === display)?.[0] ?? null;
}

/**
 * 接口报错写成界面语言的一句话：认得的错误代码翻译，认不出的原样显示。
 * 桌面端收到的是代码（`task_running`），网页端是后端的英文说明，两种都认。
 */
export function serviceErrorText(error: unknown): string {
  const code = serviceErrorCode(error);
  if (code) return i18n.t(`automation.service_error_${code}`);
  return String(error)
    .replace(/^Error:\s*/, "")
    .trim();
}
