// 跨会话桌面通知发射与去重：
// 不依赖 sessions/transcript store，可安全被 store 层调用而不产生循环依赖。

import { t } from "@/lib/i18n";
import { navigate } from "@/lib/route";
import { outcomeKeyOf, resolveSessionStatus } from "@/lib/session-status";
import type { SessionInfo, SessionStatusSummary } from "@/protocol/types";
import { usePrefs } from "@/store/prefs";
import { isViewingSession } from "@/store/tabs";

const DEDUPE_WINDOW_MS = 2500;

/** 注入打开会话回调（由 lifecycle 注册，避免 store 间循环依赖）。 */
let openSessionHandler: ((sessionId: string) => void) | null = null;
const recentNotifications = new Map<string, number>();

export function setAlertOpenSessionHandler(handler: (sessionId: string) => void): void {
  openSessionHandler = handler;
}

/** 仅用于测试重置去重缓存。 */
export function resetAlertDedupeForTest(): void {
  recentNotifications.clear();
}

/**
 * 发送桌面通知并在点击时聚焦窗口、切到目标会话。
 * - 仅在开启桌面通知且浏览器已授权时触发；
 * - 若页面在前台且用户正停留在目标会话视图中，不打扰；
 * - 短窗口内按 `dedupeKey` 去重，避免 live 事件与全局状态摘要重复弹出。
 */
export function notifySessionAlert(
  sessionId: string,
  title: string,
  body: string,
  dedupeKey: string,
): void {
  if (!usePrefs.getState().notify || typeof document === "undefined") return;
  if (!document.hidden && isViewingSession(sessionId)) return;
  if (typeof Notification === "undefined" || Notification.permission !== "granted") return;

  const now = Date.now();
  const fullKey = `${sessionId}:${dedupeKey}`;
  const lastAt = recentNotifications.get(fullKey);
  if (lastAt !== undefined && now - lastAt < DEDUPE_WINDOW_MS) return;
  recentNotifications.set(fullKey, now);
  if (recentNotifications.size > 64) {
    for (const [key, ts] of recentNotifications) {
      if (now - ts >= DEDUPE_WINDOW_MS) recentNotifications.delete(key);
    }
  }

  const notification = new Notification(title, {
    body,
    tag: `moc-${sessionId}-${dedupeKey}`,
  });
  notification.onclick = () => {
    window.focus();
    navigate("agent");
    openSessionHandler?.(sessionId);
    notification.close();
  };
}

/** 比较同一会话前后两版 `SessionStatusSummary`，在跃迁进阻塞等待或异常终态时发桌面通知。 */
export function notifyStatusTransition(
  session: SessionInfo | undefined,
  previous: SessionStatusSummary | undefined,
  current: SessionStatusSummary,
): void {
  if (!session || session.parent_session_id || current.state === "deleted") return;
  if (previous && previous.version >= current.version) return;

  const sessionTitle = current.title || session.title || t("hd.untitled");
  const prevWaiting = previous?.waiting_kind ?? null;
  const nextWaiting = current.waiting_kind ?? null;
  const prevPendingInteractions = previous?.pending_interactions ?? 0;
  const nextPendingInteractions = current.pending_interactions ?? 0;
  const prevPlans = previous?.pending_plans ?? session.pending_plans ?? 0;
  const nextPlans = current.pending_plans ?? 0;

  if (
    nextWaiting === "permission" &&
    (prevWaiting !== "permission" || nextPendingInteractions > prevPendingInteractions)
  ) {
    notifySessionAlert(session.id, t("notify.permission"), sessionTitle, "waiting:permission");
    return;
  }
  if (
    nextWaiting === "workflow_approval" &&
    (prevWaiting !== "workflow_approval" || nextPendingInteractions > prevPendingInteractions)
  ) {
    notifySessionAlert(
      session.id,
      t("notify.workflow_approval"),
      sessionTitle,
      "waiting:workflow_approval",
    );
    return;
  }
  if (nextWaiting === "browser" && !previous?.browser_waiting && current.browser_waiting) {
    notifySessionAlert(session.id, t("notify.browser"), sessionTitle, "waiting:browser");
    return;
  }
  if (
    nextWaiting === "ask" &&
    (prevWaiting !== "ask" || nextPendingInteractions > prevPendingInteractions)
  ) {
    notifySessionAlert(session.id, t("notify.ask"), sessionTitle, "waiting:ask");
    return;
  }
  if (nextWaiting === "plan" && nextPlans > prevPlans) {
    notifySessionAlert(session.id, t("notify.plan"), sessionTitle, `waiting:plan:${nextPlans}`);
    return;
  }

  // 异常终态跃迁通知（需有 previous 且当前刚结束或新出现错误指纹，避免初次拉列表弹旧错误）
  if (!previous) return;
  const prevOutcomeKey = outcomeKeyOf(previous);
  const nextOutcomeKey = outcomeKeyOf(current);
  if (!nextOutcomeKey || nextOutcomeKey === prevOutcomeKey) return;

  const resolved = resolveSessionStatus({
    session,
    summary: current,
    active: false,
  });
  if (resolved.category === "error") {
    const body = resolved.detail
      ? t("notify.body_with_detail", { session: sessionTitle, detail: resolved.detail })
      : sessionTitle;
    notifySessionAlert(session.id, t("notify.failed"), body, `error:${nextOutcomeKey}`);
  } else if (resolved.category === "warning") {
    const body = t("notify.body_with_detail", {
      session: sessionTitle,
      detail: resolved.label,
    });
    notifySessionAlert(session.id, t("notify.stopped"), body, `stopped:${nextOutcomeKey}`);
  }
}
