/** 动作树的增删查改（编辑页使用）。 */
import type {
  AutomationAction,
  AutomationActionKind,
  ConditionGroup,
  ConditionItem,
  EventMatcher,
  IssueField,
} from "@api/automation";
import { EVENT_VARIABLES } from "./automationText";

let nextActionId = 0;

/** 生成动作的本地标识，用于编辑器里的列表 key 和选中状态。 */
export function newActionId(): string {
  nextActionId += 1;
  return `a${Date.now().toString(36)}${nextActionId}`;
}

export function createAction(kind: AutomationActionKind): AutomationAction {
  const id = newActionId();
  switch (kind) {
    case "command":
      return { kind, id, text: "", when_unmet: "fail" };
    case "wait":
      return { kind, id, seconds: 60 };
    case "start":
      return { kind, id, wait_ready: true, timeout_seconds: 300, when_unmet: "skip" };
    case "stop":
      return { kind, id, force_after_seconds: 120, when_unmet: "skip" };
    case "restart":
      return { kind, id, wait_ready: true, timeout_seconds: 300 };
    case "backup":
      return { kind, id, contents: ["world", "config", "plugins"], when_running: "skip" };
    case "notify":
      return { kind, id, title: "", message: "" };
    case "listen":
      return {
        kind,
        id,
        matcher: {
          event: "custom",
          players: [],
          keyword: "",
          prefix_pattern: "",
          body_pattern: "",
        },
        timeout_seconds: 30,
        on_match: [],
        on_timeout: [],
      };
    case "record_start":
    case "record_stop":
    case "break":
    case "continue":
      return { kind, id };
    case "end":
      return { kind, id, success: false };
    case "if":
      return { kind, id, condition: emptyConditionGroup(), on_true: [], on_false: [] };
    case "loop":
      return { kind, id, times: "3", variable: "i", exit: null, body: [], on_exit_unmet: [] };
    case "set_variable":
      return { kind, id, name: "", value: "" };
  }
}

/** 新建判断、打开循环退出条件时的初始条件：一条空的“等于”。 */
export function emptyConditionGroup(): ConditionGroup {
  return { join: "all", items: [emptyCondition()] };
}

export function emptyCondition(): ConditionItem {
  return { kind: "condition", left: "", op: "eq", right: "" };
}

/** 带分支的动作（监听、判断、循环）的两个分支，按编号顺序；其他动作为空。 */
export function branchesOf(action: AutomationAction): AutomationAction[][] {
  switch (action.kind) {
    case "listen":
      return [action.on_match, action.on_timeout];
    case "if":
      return [action.on_true, action.on_false];
    case "loop":
      return [action.body, action.on_exit_unmet];
    default:
      return [];
  }
}

/** 一步里各输入项的问题（已翻译），来自后端的检查。 */
export type StepErrors = Partial<Record<IssueField, string>>;

/** 一步外面的一层：哪个带分支的动作、在它的第几个分支里（0 或 1）。 */
export interface Enclosing {
  action: AutomationAction;
  branch: number;
  /** 这个动作所在的列表和位置。 */
  list: AutomationAction[];
  index: number;
}

export interface ActionLocation {
  list: AutomationAction[];
  index: number;
  action: AutomationAction;
  /** 嵌套层数：顶层为 0，每进一层分支加 1。 */
  depth: number;
  /** 外面的各层（由外到内），用来算这一步能用哪些变量、在不在循环里。 */
  enclosing: Enclosing[];
}

export function locate(
  list: AutomationAction[],
  id: string,
  enclosing: Enclosing[] = [],
): ActionLocation | null {
  for (const [index, action] of list.entries()) {
    if (action.id === id) return { list, index, action, depth: enclosing.length, enclosing };
    for (const [branch, inner] of branchesOf(action).entries()) {
      const found = locate(inner, id, [...enclosing, { action, branch, list, index }]);
      if (found) return found;
    }
  }
  return null;
}

/** 在不在循环里（循环体内，含其中的其他分支）：“跳出循环”“下一轮”只在这里可用。 */
export function insideLoop(enclosing: Enclosing[]): boolean {
  return enclosing.some((outer) => outer.action.kind === "loop" && outer.branch === 0);
}

/** 自定义规则里命名分组的名字（前缀、正文两个正则的都算），即监听、触发匹配到后带出的变量。 */
export function matcherVariables(matcher: EventMatcher): string[] {
  if (matcher.event !== "custom") return EVENT_VARIABLES[matcher.event];
  const names = [matcher.prefix_pattern, matcher.body_pattern].flatMap((pattern) =>
    [...pattern.matchAll(/\(\?P?<([A-Za-z_]\w*)>/g)].map((match) => match[1]),
  );
  return [...new Set(names)];
}

/**
 * 某一步能用的变量：触发事件的变量，外面各层“监听到了”分支的变量、循环变量，
 * 以及同一层或外层在它前面设置过的变量（分支里设置的出了分支就没了）。
 */
export function variablesAt(location: ActionLocation, triggerVariables: string[]): string[] {
  const names = new Set(triggerVariables);
  const addSetBefore = (list: AutomationAction[], index: number) => {
    for (const action of list.slice(0, index)) {
      if (action.kind === "set_variable" && action.name.trim()) names.add(action.name.trim());
    }
  };
  for (const outer of location.enclosing) {
    addSetBefore(outer.list, outer.index);
    const { action, branch } = outer;
    if (action.kind === "listen" && branch === 0) {
      for (const name of matcherVariables(action.matcher)) names.add(name);
    }
    if (action.kind === "loop" && branch === 0 && action.variable.trim()) {
      names.add(action.variable.trim());
    }
  }
  addSetBefore(location.list, location.index);
  return [...names];
}

/** 所有动作（含分支内）的扁平列表，从上往下的顺序：带分支的动作之后是它的第一个分支，再是第二个。 */
export function flatten(list: AutomationAction[]): AutomationAction[] {
  return list.flatMap((action) => [action, ...branchesOf(action).flatMap(flatten)]);
}

/** 每一步是第几步：从上往下连续数（从 1 起），分支里的步骤也接着数。编辑页左边列表和右栏共用。 */
export function stepNumbers(list: AutomationAction[]): Map<string, number> {
  return new Map(flatten(list).map((action, index) => [action.id, index + 1]));
}
