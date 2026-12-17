/**
 * 自动任务的页面提示：执行失败、没执行、“桌面通知”动作时在右上角弹提示框，
 * 点“查看”打开这个任务的记录。
 *
 * 发系统通知还是页面提示由宿主决定：桌面端想要系统通知、软件又不在前台时直接发系统通知，
 * 不推到这里。标题、正文和点开要打开的记录都由宿主按软件语言算好，这里只显示。
 */
import { onMounted, onUnmounted } from "vue";
import { useRouter } from "vue-router";
import { useToast } from "cmzya-modern-ui";
import { i18n } from "@language";
import {
  automationApi,
  type AutomationNoticeView,
  type AutomationOpenTarget,
} from "@api/automation";

/**
 * 在根组件里调用一次，整个软件里都能收到提醒：
 * - 执行失败、未执行、“桌面通知”动作的页面提示；
 * - 点开系统通知后（可能是刚把窗口重新打开）切到对应的记录。
 */
export function useAutomationNotices() {
  const router = useRouter();
  const toast = useToast();
  const stops: (() => void)[] = [];

  function open(target: AutomationOpenTarget) {
    router.push({
      name: "automation",
      query: {
        open: target.task_id,
        server: target.server_id,
        view: target.view,
        ...(target.at ? { at: target.at } : {}),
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

  const tones = { failed: "error", skipped: "warning", message: "info" } as const;

  function showNotice(view: AutomationNoticeView) {
    push(tones[view.notice.kind], view.title, view.body, view.target);
  }

  async function openPending() {
    try {
      const target = await automationApi.takeOpenTarget();
      if (target) open(target);
    } catch (error) {
      console.error("Failed to open the automation record from a notification:", error);
    }
  }

  /** 页面不在、窗口看不见时宿主存着的提示：开始监听之后取走弹出。 */
  async function showHeld() {
    try {
      for (const view of await automationApi.takePageNotices()) showNotice(view);
    } catch (error) {
      console.error("Failed to take held automation notices:", error);
    }
  }

  onMounted(() => {
    const notices = automationApi.onNotice(showNotice);
    const openRequests = automationApi.onOpenRequest(() => void openPending());
    stops.push(notices, openRequests);
    // 监听注册好了再取：取走之后宿主就直接推送，监听还没好时推的会丢
    void notices.ready.then(showHeld);
    // 点通知时窗口可能是重新创建的：页面起来后看看有没有要打开的
    void openRequests.ready.then(openPending);
  });
  onUnmounted(() => stops.forEach((stop) => stop()));
}
