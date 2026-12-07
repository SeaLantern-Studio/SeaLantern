/**
 * 自动任务的页面提示：执行失败或没执行时在右上角弹提示框，点“查看”打开这个任务的记录。
 *
 * 弹不弹、弹哪种由后端按任务的提醒设置决定（软件在前台时系统通知也改成页面提示），
 * 这里只负责显示。系统通知用同一套文案。
 */
import { onMounted, onUnmounted } from "vue";
import { useRouter } from "vue-router";
import { useToast } from "cmzya-modern-ui";
import { i18n } from "@language";
import { useServerStore } from "@stores/serverStore";
import { automationApi, type AutomationNotice } from "@api/automation";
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

/** 在根组件里调用一次，整个软件里都能收到提醒。 */
export function useAutomationNotices() {
  const router = useRouter();
  const toast = useToast();
  const serverStore = useServerStore();
  let unlisten: (() => void) | null = null;

  function show(notice: AutomationNotice) {
    const server = serverStore.servers.find((item) => item.id === notice.server_id);
    const { title, body } = noticeText(notice, server?.name ?? notice.server_id);
    const push = notice.kind === "failed" ? toast.error : toast.warning;
    const id = push({
      title,
      description: body,
      duration: 8_000,
      action: {
        label: i18n.t("automation.notice_view"),
        onClick: () => {
          toast.remove(id);
          router.push({
            name: "automation",
            query: {
              open: notice.task_id,
              server: notice.server_id,
              ...(notice.kind === "failed"
                ? { view: "runs", at: notice.run_started_at, run: notice.run_id }
                : { view: "skipped", at: notice.skip.at, skip: notice.skip.id }),
            },
          });
        },
      },
    });
  }

  onMounted(() => {
    unlisten = automationApi.onNotice(show);
  });
  onUnmounted(() => unlisten?.());
}
