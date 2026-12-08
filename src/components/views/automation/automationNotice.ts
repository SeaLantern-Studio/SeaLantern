/**
 * 自动任务的页面提示：执行失败或没执行时在右上角弹提示框，点“查看”打开这个任务的记录。
 *
 * 弹不弹、弹哪种由后端按任务的提醒设置决定：设成系统通知、软件又不在前台时，
 * 桌面端直接发系统通知（文字由后端按同一份语言文件拼），不推到这里。
 */
import { onMounted, onUnmounted } from "vue";
import { useRouter } from "vue-router";
import { useToast } from "cmzya-modern-ui";
import { i18n } from "@language";
import { useServerStore } from "@stores/serverStore";
import {
  automationApi,
  type AutomationMessage,
  type AutomationNotice,
  type AutomationOpenTarget,
} from "@api/automation";
import { skippedTrigger } from "./automationText";
import { errorText } from "./runText";

/** 标题说明发生了什么，正文写哪个服务器上的哪个任务、因为什么。 */
export function noticeText(notice: AutomationNotice, serverName: string) {
  const base = { server: serverName, task: notice.task_name };
  if (notice.kind === "failed") {
    return {
      title: i18n.t("automation.notice_failed_title"),
      body: i18n.t("automation.notice_failed_body", { ...base, reason: errorText(notice.error) }),
    };
  }
  const trigger = skippedTrigger(notice.skip);
  return {
    title: i18n.t("automation.notice_skipped_title"),
    body: i18n.t("automation.notice_skipped_body", {
      ...base,
      reason: i18n.t(`automation.notice_skip_${notice.skip.reason}`),
      trigger: trigger ? i18n.t("automation.notice_skip_trigger", { trigger }) : "",
    }),
  };
}

/** 点开提醒或通知时要打开的记录。 */
export function noticeTarget(notice: AutomationNotice): AutomationOpenTarget {
  return notice.kind === "failed"
    ? {
        server_id: notice.server_id,
        task_id: notice.task_id,
        view: "runs",
        at: notice.run_started_at,
        run_id: notice.run_id,
      }
    : {
        server_id: notice.server_id,
        task_id: notice.task_id,
        view: "skipped",
        at: notice.skip.at,
        skip_id: notice.skip.id,
      };
}

/**
 * 在根组件里调用一次，整个软件里都能收到提醒：
 * - 执行失败、未执行的页面提示；
 * - “桌面通知”动作在软件前台时改发的页面提示；
 * - 点开系统通知后（可能是刚把窗口重新打开）切到对应的记录。
 */
export function useAutomationNotices() {
  const router = useRouter();
  const toast = useToast();
  const serverStore = useServerStore();
  const stops: (() => void)[] = [];

  function open(target: AutomationOpenTarget) {
    router.push({
      name: "automation",
      query: {
        open: target.task_id,
        server: target.server_id,
        view: target.view,
        at: target.at,
        ...(target.run_id ? { run: target.run_id } : {}),
        ...(target.skip_id ? { skip: target.skip_id } : {}),
      },
    });
  }

  function push(
    tone: "error" | "warning" | "info",
    title: string,
    body: string,
    target: AutomationOpenTarget,
  ) {
    const id = toast[tone]({
      title,
      description: body,
      duration: 8_000,
      action: {
        label: i18n.t("automation.notice_view"),
        onClick: () => {
          toast.remove(id);
          open(target);
        },
      },
    });
  }

  function showNotice(notice: AutomationNotice) {
    const server = serverStore.servers.find((item) => item.id === notice.server_id);
    const { title, body } = noticeText(notice, server?.name ?? notice.server_id);
    push(notice.kind === "failed" ? "error" : "warning", title, body, noticeTarget(notice));
  }

  function showMessage(message: AutomationMessage) {
    push("info", message.title, message.body, {
      server_id: message.server_id,
      task_id: message.task_id,
      view: "runs",
      at: message.run_started_at,
      run_id: message.run_id,
    });
  }

  async function openPending() {
    try {
      const target = await automationApi.takeOpenTarget();
      if (target) open(target);
    } catch (error) {
      console.error("Failed to open the automation record from a notification:", error);
    }
  }

  onMounted(() => {
    stops.push(
      automationApi.onNotice(showNotice),
      automationApi.onMessage(showMessage),
      automationApi.onOpenRequest(() => void openPending()),
    );
    // 点通知时窗口可能是重新创建的：页面起来后看看有没有要打开的
    void openPending();
  });
  onUnmounted(() => stops.forEach((stop) => stop()));
}
