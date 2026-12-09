/** 动作树的增删查改（编辑页使用）。 */
import type { AutomationAction, AutomationActionKind, StepPathPart } from "@api/automation";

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
        matcher: { event: "custom", players: [], keyword: "", pattern: "" },
        timeout_seconds: 30,
        on_match: [],
        on_timeout: [],
      };
    case "record_start":
    case "record_stop":
      return { kind, id };
    case "end":
      return { kind, id, success: false };
  }
}

export interface ActionLocation {
  list: AutomationAction[];
  index: number;
  action: AutomationAction;
  /** 嵌套层数：顶层为 0，监听分支内每深一层加 1。 */
  depth: number;
  /** 步骤位置，和执行记录里的写法相同，例如 `[3, "on_match", 1]`。 */
  path: StepPathPart[];
}

export function locate(
  list: AutomationAction[],
  id: string,
  depth = 0,
  path: ActionLocation["path"] = [],
): ActionLocation | null {
  for (const [index, action] of list.entries()) {
    const here = [...path, index + 1];
    if (action.id === id) return { list, index, action, depth, path: here };
    if (action.kind === "listen") {
      const found =
        locate(action.on_match, id, depth + 1, [...here, "on_match"]) ??
        locate(action.on_timeout, id, depth + 1, [...here, "on_timeout"]);
      if (found) return found;
    }
  }
  return null;
}

/** 所有动作（含分支内）的扁平列表，从上往下的顺序：监听步骤之后是它的成功分支，再是超时分支。 */
export function flatten(list: AutomationAction[]): AutomationAction[] {
  return list.flatMap((action) =>
    action.kind === "listen"
      ? [action, ...flatten(action.on_match), ...flatten(action.on_timeout)]
      : [action],
  );
}

/** 每一步是第几步：从上往下连续数（从 1 起），分支里的步骤也接着数。编辑页左边列表和右栏共用。 */
export function stepNumbers(list: AutomationAction[]): Map<string, number> {
  return new Map(flatten(list).map((action, index) => [action.id, index + 1]));
}

/** 监听动作紧跟在发送命令后面时，会在命令发出前开始监听。 */
export function listensEarly(list: AutomationAction[], index: number): boolean {
  return list[index]?.kind === "listen" && list[index - 1]?.kind === "command";
}
