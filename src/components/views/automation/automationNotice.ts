/**
 * 自动任务提醒的文字和要打开的记录（页面提示用，弹出逻辑在 `@composables/useAutomationNotices`）。
 */
import { i18n } from "@language";
import type { AutomationNotice, AutomationOpenTarget } from "@api/automation";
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
