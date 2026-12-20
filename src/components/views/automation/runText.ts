/** 执行记录相关的图标、颜色和文案，日程视图和记录抽屉共用。 */
import type { Component } from "vue";
import {
  Ban,
  CircleAlert,
  CircleCheck,
  CircleDashed,
  CircleSlash,
  CircleSlash2,
  Hand,
  Hourglass,
  ListX,
  Loader,
  ShieldAlert,
  SkipForward,
} from "lucide-vue-next";
import { i18n } from "@language";
import type {
  AutomationAction,
  AutomationRun,
  TimeSegment,
  RunError,
  RunMessage,
  RunStatus,
  SkipReason,
  SkippedTrigger,
  RunStep,
  ConditionCheck,
  AutomationTask,
} from "@api/automation";
import { flatten } from "./actionTree";
import {
  actionKindLabel,
  describeAction,
  describeCondition,
  eventLabel,
  labelValue,
  listText,
  skippedTrigger,
  valuesText,
} from "./automationText";

/** 动作的一句话名称：类型加内容，例如“发送命令：say hi”。 */
export function actionLabel(action: AutomationAction): string {
  if (action.kind === "wait") return i18n.t("automation.step_wait", { n: action.seconds });
  const kind = actionKindLabel(action.kind);
  const detail = describeAction(action);
  return detail ? i18n.t("automation.step_label", { kind, detail }) : kind;
}

/** 后端给的说明代码翻成当前语言；新代码还没有译文时直接显示代码。 */
export function messageText(message: RunMessage): string {
  const key = `automation.msg_${message.code}`;
  return i18n.te(key) ? i18n.t(key, message.params) : message.code;
}

/** 失败原因，带上是第几步。 */
export function errorText(error: RunError): string {
  const reason = messageText(error.message);
  if (error.step === null) return reason;
  const step = i18n.t("automation.step_n", { n: error.step });
  return i18n.t("automation.error_at_step", { step, reason });
}

/** 执行结果，加上日程视图里还没到时间的“计划中”和触发了但没执行的“未执行”。 */
export type EntryStatus = RunStatus | "planned" | "skipped";

export const RUN_STATUS_ICONS: Record<EntryStatus, Component> = {
  queued: Hourglass,
  running: Loader,
  succeeded: CircleCheck,
  succeeded_with_skips: SkipForward,
  failed: CircleAlert,
  cancelled: Hand,
  interrupted: Ban,
  missed: CircleSlash,
  planned: CircleDashed,
  skipped: CircleSlash2,
};

/**
 * 日程里还没到时间的定时执行：一次，或合并的同一任务的多次。按任务现在的设置推算，
 * 库里没有这条记录；详情里列出计划的时间和到时会执行的动作。
 */
export interface PlannedRun {
  planned: true;
  /** 日程里用来标出正在看的那一行。 */
  id: string;
  task_id: string;
  task_name: string;
  /** 第一次的时间。 */
  at: string;
  /** 计划的所有时间点，按等间隔分段（和错过的时间点同一种写法）。 */
  times: TimeSegment[];
  actions: AutomationAction[];
}

/**
 * 一条记录：一次执行、一次触发了但没执行，或日程里计划中的一次。
 * 详情抽屉、日程和记录列表都按记录处理。
 */
export type RunRecord = AutomationRun | SkippedTrigger | PlannedRun;

export function isSkip(record: RunRecord): record is SkippedTrigger {
  return "reason" in record;
}

export function isPlanned(record: RunRecord): record is PlannedRun {
  return "planned" in record;
}

/** 计划中的那次要执行的动作，所有分支（监听、判断、循环）里的都展开，带上第几步（和编辑页的编号一致）。 */
export function plannedSteps(
  actions: AutomationAction[],
): { number: number; action: AutomationAction }[] {
  return flatten(actions).map((action, index) => ({ number: index + 1, action }));
}

/** 记录的时间和结果，详情抽屉标题、列表行共用。 */
export function recordHead(record: RunRecord) {
  if (isPlanned(record)) {
    return {
      at: record.at,
      status: "planned" as EntryStatus,
      tone: "is-muted",
      label: i18n.t("automation.status_planned"),
      taskName: record.task_name,
      deleted: false,
    };
  }
  if (isSkip(record)) {
    return {
      at: record.at,
      status: "skipped" as EntryStatus,
      tone: "is-warning",
      label: i18n.t("automation.status_skipped"),
      taskName: record.task_name,
      deleted: record.task_deleted,
    };
  }
  return {
    at: record.started_at,
    status: record.status as EntryStatus,
    tone: RUN_STATUS_TONE[record.status],
    label: i18n.t(`automation.status_${record.status}`),
    taskName: record.task_name,
    deleted: record.task_deleted,
  };
}

/** 没执行的原因，记录抽屉的“未执行”标签页和日程视图共用。 */
export const SKIP_REASON_ICONS: Record<SkipReason, Component> = {
  rate_limit: ShieldAlert,
  running: SkipForward,
  // 不用沙漏：日程里“排队中”就是沙漏，两者会挨在一起
  queue_full: ListX,
};

/** 一次没执行的触发的一句话说明：原因加上是怎么触发的（和执行记录抽屉里的写法一致）。 */
export function describeSkip(item: SkippedTrigger): string {
  const reason = i18n.t(`automation.skip_reason_${item.reason}`);
  const trigger = skippedTrigger(item);
  return trigger ? labelValue(reason, trigger) : reason;
}

/** 结果标签的颜色，和任务卡片上的一致。 */
const RUN_STATUS_TONE: Record<RunStatus, string> = {
  queued: "is-muted",
  running: "is-running",
  succeeded: "is-success",
  succeeded_with_skips: "is-warning",
  failed: "is-error",
  cancelled: "is-muted",
  interrupted: "is-error",
  // 错过不是执行出错（软件没在运行），和未执行一样用警告色
  missed: "is-warning",
};

/**
 * 一次执行的一句话说明：错误、跳过原因，或者是什么触发的。
 * `withEvent` 为 false 时省掉事件名，只写变量（同一个任务的记录列表里事件都一样）。
 */
export function describeRun(run: AutomationRun, withEvent = true): string {
  if (run.status === "missed") return i18n.t("automation.detail_missed");
  if (run.status === "queued" && withEvent) return i18n.t("automation.detail_queued");
  if (run.error) return errorText(run.error);
  // 取消时正在执行的那一步记为跳过（原因“已取消”），状态标签已经说明了，不再重复
  const skipped =
    run.status === "cancelled" ? undefined : run.steps.find((step) => step.status === "skipped");
  if (skipped)
    return i18n.t("automation.detail_skipped", {
      label: actionLabel(skipped.action),
      reason: skipped.message ? messageText(skipped.message) : "",
    });
  if (run.trigger.kind === "manual") return i18n.t("automation.detail_manual");
  const vars = Object.entries(run.trigger.variables);
  if (run.trigger.kind === "event" && run.trigger.event) {
    const label = eventLabel(run.trigger.event);
    const values = valuesText(vars.map(([, value]) => value));
    if (!withEvent) return values;
    return vars.length > 0 ? labelValue(label, values) : label;
  }
  return "";
}

/** 相对今天的天数，超出“昨天到后天”时为 null。 */
function relativeDay(date: Date, now: number): number | null {
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  const day = new Date(date);
  day.setHours(0, 0, 0, 0);
  const diff = Math.round((day.getTime() - today.getTime()) / 86_400_000);
  return diff >= -1 && diff <= 2 ? diff : null;
}

/** 按天分组的主标题：近几天用“今天”等，其余直接写日期（跨年时带年份）。 */
export function dayName(date: Date, now: number): string {
  const diff = relativeDay(date, now);
  if (diff !== null) return i18n.t(`automation.day_${diff + 1}`);
  return date.toLocaleDateString(i18n.getLocale(), {
    year: date.getFullYear() === new Date(now).getFullYear() ? undefined : "numeric",
    month: "long",
    day: "numeric",
  });
}

/** 副标题：主标题是相对日期时补上日期和星期，否则只补星期。 */
export function dayDate(date: Date, now: number): string {
  if (relativeDay(date, now) === null) {
    return date.toLocaleDateString(i18n.getLocale(), { weekday: "short" });
  }
  return date.toLocaleDateString(i18n.getLocale(), {
    month: "long",
    day: "numeric",
    weekday: "short",
  });
}

export function clock(date: Date): string {
  return date.toLocaleTimeString(i18n.getLocale(), { hour: "2-digit", minute: "2-digit" });
}

/** 完整的日期和时间，精确到秒。 */
export function fullTime(iso: string): string {
  return new Date(iso).toLocaleString(i18n.getLocale(), {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

/** 执行详情里的一行：普通步骤，或一个循环（下面按轮折叠）。 */
export type StepNode =
  | { kind: "step"; step: RunStep }
  | { kind: "loop"; step: RunStep; rounds: { round: number; nodes: StepNode[] }[] };

/**
 * 把执行记录的步骤按循环分组：循环步骤后面紧跟的、轮次层数更深的步骤属于这个循环，
 * 再按这一层的第几轮分开。“跑满仍未满足退出条件”分支的步骤不在循环里，照常排在后面。
 */
export function stepTree(steps: RunStep[], depth = 0): StepNode[] {
  const nodes: StepNode[] = [];
  let index = 0;
  while (index < steps.length) {
    const step = steps[index];
    index += 1;
    if (step.action.kind !== "loop" || step.rounds.length !== depth) {
      nodes.push({ kind: "step", step });
      continue;
    }
    const inner: RunStep[] = [];
    while (index < steps.length && steps[index].rounds.length > depth) {
      inner.push(steps[index]);
      index += 1;
    }
    const rounds: { round: number; nodes: StepNode[] }[] = [];
    for (const item of inner) {
      const round = item.rounds[depth];
      const last = rounds[rounds.length - 1];
      if (last && last.round === round) last.nodes.push({ kind: "step", step: item });
      else rounds.push({ round, nodes: [{ kind: "step", step: item }] });
    }
    for (const group of rounds) {
      group.nodes = stepTree(
        group.nodes.map((node) => node.step),
        depth + 1,
      );
    }
    nodes.push({ kind: "loop", step, rounds });
  }
  return nodes;
}

/** 这些步骤里有没有失败的（含循环里的）：失败的那一轮默认展开。 */
export function hasFailedStep(nodes: StepNode[]): boolean {
  return nodes.some(
    (node) =>
      node.step.status === "failed" ||
      (node.kind === "loop" && node.rounds.some((group) => hasFailedStep(group.nodes))),
  );
}

/** 判断、循环退出条件的实际值，例如「5 > 3（成立）、Steve = Alex（不成立）」。 */
export function checksText(checks: ConditionCheck[]): string {
  return listText(
    checks.map((check) =>
      i18n.t("automation.check_item", {
        condition: describeCondition(check),
        result: i18n.t(check.met ? "automation.check_met" : "automation.check_unmet"),
      }),
    ),
  );
}

/** 正在执行到哪一步，例如“第 4/6 步（第 3/20 轮）：发送命令：say hi”。卡片和记录抽屉共用。 */
export function runningText(running: NonNullable<AutomationTask["running"]>): string {
  const params = {
    step: running.step,
    total: running.total,
    label: actionLabel(running.action),
  };
  return running.round
    ? i18n.t("automation.running_step_round", {
        ...params,
        round: running.round.current,
        rounds: running.round.total,
      })
    : i18n.t("automation.running_step", params);
}
