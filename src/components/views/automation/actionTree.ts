/** 动作树的增删查改（编辑页使用）。 */
import type {
  AutomationAction,
  AutomationActionKind,
  ConditionGroup,
  ConditionItem,
  IssueField,
  LoopExit,
} from "@api/automation";

let nextActionId = 0;

/** 生成动作的本地标识，用于编辑器里的列表 key 和选中状态。 */
function newActionId(): string {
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
interface Enclosing {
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

/**
 * 关掉的循环退出条件，按循环步骤记着：再打开时恢复（只在这次编辑里，不保存）。
 * 放在模块里而不是编辑器组件里：选别的步骤再回来，编辑器会重建。
 */
export const stashedExits = new WeakMap<object, LoopExit>();

/** 变量在命令、条件里的写法，例如 {player}。 */
export const varToken = (name: string) => `{${name}}`;

/** 所有动作（含分支内）的扁平列表，从上往下的顺序：带分支的动作之后是它的第一个分支，再是第二个。 */
export function flatten(list: AutomationAction[]): AutomationAction[] {
  return list.flatMap((action) => [action, ...branchesOf(action).flatMap(flatten)]);
}

/**
 * 每一步是第几步：从上往下连续数（从 1 起），分支里的步骤也接着数。编辑页左边列表和右栏共用。
 * 和执行记录里的步骤号是同一种数法（后端 `AutomationAction::count`）；加步骤时要立刻显示，
 * 所以前端自己数。
 */
export function stepNumbers(list: AutomationAction[]): Map<string, number> {
  return new Map(flatten(list).map((action, index) => [action.id, index + 1]));
}
