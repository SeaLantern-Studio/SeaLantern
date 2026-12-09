/**
 * 自动任务提醒的文字和要打开的记录（页面提示用，弹出逻辑在 `@composables/useAutomationNotices`）。
 *
 * 同样的提醒发成系统通知时，文字由桌面后端拼（`src-tauri/src/desktop/automation_text.rs`），
 * 要打开的记录由 `OpenTarget::for_notice`（`crates/contract/src/automation/mod.rs`）算。
 * 改这里的文字或打开位置时，那两处要一起改。
 */
import { i18n } from "@language";
import type { AutomationNotice, AutomationOpenTarget } from "@api/automation";
import { skippedTrigger } from "./automationText";
import { errorText } from "./runText";

/**
 * 标题说明发生了什么，正文写哪个服务器上的哪个任务、因为什么；
 * “桌面通知”动作用它自己的标题和正文。
 */
export function noticeText(notice: AutomationNotice, serverName: string) {
  if (notice.kind === "message") return { title: notice.title, body: notice.body };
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
  return notice.kind === "failed" || notice.kind === "message"
    ? {
        server_id: notice.server_id,
        task_id: notice.task_id,
        view: "runs",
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
