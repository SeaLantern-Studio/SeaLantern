import { computed, inject, type InjectionKey, type Ref } from "vue";
import { useServerStore } from "@stores/serverStore";

/**
 * 编辑页正在编辑的任务属于哪台服务器。前缀规则、规则测试要用这台，
 * 不能用侧边栏当前选中的服务器（两者可能不同，比如从提醒打开别的服务器的任务）。
 */
export const TASK_SERVER: InjectionKey<Ref<string>> = Symbol("automation-task-server");

/** 任务所属的服务器；不在编辑页里（没有提供）时退回当前选中的服务器。 */
export function useTaskServer(): Ref<string> {
  const serverStore = useServerStore();
  return inject(
    TASK_SERVER,
    computed(() => serverStore.currentServerId || ""),
    true,
  );
}
