// 全局会话状态汇总 Hook、浏览器标签页标题前缀与动态 SVG Favicon 状态角标。

import { useCallback, useEffect, useMemo } from "react";
import { useT } from "@/lib/i18n";
import { useRoute } from "@/lib/route";
import {
  type ResolvedSessionStatus,
  resolveSessionStatus,
  type StatusBucketSummary,
  summarizeStatuses,
} from "@/lib/session-status";
import type { SessionInfo } from "@/protocol/types";
import { useBrowser } from "@/store/browser";
import { type DismissedSessionAlerts, useSessionMeta } from "@/store/session-meta";
import { allSessions, useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";

const DEFAULT_FAVICON_HREF = "/favicon.svg";

function buildFaviconSvg(dotColor: string): string {
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="6 6 52 52">` +
    `<style>.m{stroke:#171717}.d{fill:#3b6ff5}.r{stroke:#ffffff}@media(prefers-color-scheme:dark){.m{stroke:#e6e6e6}.d{fill:#6d97ff}.r{stroke:#141414}}</style>` +
    `<path class="m" d="M13 46V27.5a9.5 9.5 0 0 1 19 0V46M32 27.5a9.5 9.5 0 0 1 19 0V33.5" fill="none" stroke-width="6.5" stroke-linecap="round" stroke-linejoin="round"/>` +
    `<circle class="d" cx="51" cy="45.8" r="3.45"/>` +
    `<circle class="r" cx="48.5" cy="15.5" r="7.5" fill="${dotColor}" stroke-width="2.5"/>` +
    `</svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

const FAVICON_BY_LEAD: Record<"waiting" | "error" | "warning" | "todo" | "unread", string> = {
  waiting: buildFaviconSvg("#d97706"),
  error: buildFaviconSvg("#dc2626"),
  warning: buildFaviconSvg("#d97706"),
  todo: buildFaviconSvg("#3b6ff5"),
  unread: buildFaviconSvg("#3b6ff5"),
};

/** 仅订阅状态摘要与活跃会话元数据（不订阅流式正文切片），供全局汇总与侧栏徽标复用。 */
export function useSessionStatusResolver(
  active: string | null,
): (session: SessionInfo) => ResolvedSessionStatus {
  const translate = useT();
  const statuses = useSessions((state) => state.statuses);
  const unread = useSessionMeta((state) => state.unread);
  const todos = useSessionMeta((state) => state.todos);
  const dismissedAlerts = useSessionMeta((state) => state.dismissedAlerts);

  const activeActivity = useTranscript((state) => (active ? state.activity[active] : undefined));
  const activeMeta = useTranscript((state) => (active ? state.metaBySession[active] : undefined));
  const activePerms = useTranscript((state) =>
    active ? (state.permissions[active]?.length ?? 0) : 0,
  );
  const activeAsks = useTranscript((state) => (active ? (state.asks[active]?.length ?? 0) : 0));
  const activeCompacting = useUi((state) =>
    active ? Boolean(state.compactingSessions[active]) : false,
  );
  const activeBrowserWaiting = useBrowser((state) =>
    active
      ? Boolean(
          state.bySession[active]?.state?.active &&
            state.bySession[active]?.state?.control_mode === "waiting_for_user",
        )
      : false,
  );
  const activeSwarm = activeMeta?.swarm;
  const activePendingPlans = useMemo(
    () => activeMeta?.plans.filter((plan) => plan.status === "submitted").length,
    [activeMeta?.plans],
  );

  return useCallback(
    (session: SessionInfo) => {
      const isActive = session.id === active;
      return resolveSessionStatus({
        session,
        summary: statuses[session.id],
        active: isActive,
        local: isActive
          ? {
              running: Boolean(activeActivity?.running),
              compacting: activeCompacting,
              pendingPermissions: activePerms,
              pendingAsks: activeAsks,
              pendingPlans: activePendingPlans,
              browserWaiting: activeBrowserWaiting,
              swarm: activeSwarm,
            }
          : undefined,
        unread: Boolean(unread[session.id]),
        todo: Boolean(todos[session.id]),
        dismissedAlerts: dismissedAlerts[session.id],
        translate,
      });
    },
    [
      active,
      statuses,
      unread,
      todos,
      dismissedAlerts,
      activeActivity?.running,
      activeCompacting,
      activePerms,
      activeAsks,
      activePendingPlans,
      activeBrowserWaiting,
      activeSwarm,
      translate,
    ],
  );
}

/** 汇总所有顶层会话的状态分布，供 AppRail 与浏览器标签页标题/Favicon 共用。 */
export function useGlobalSessionSummary(): {
  summary: StatusBucketSummary;
  backgroundSummary: StatusBucketSummary;
  activeSession: SessionInfo | undefined;
  activeDismissibleAlerts: DismissedSessionAlerts | undefined;
} {
  const translate = useT();
  const list = useSessions((state) => state.list);
  const extra = useSessions((state) => state.extra);
  const active = useTabs((state) => state.active);
  const resolve = useSessionStatusResolver(active);

  return useMemo(() => {
    const sessions = allSessions({ list, extra });
    const allResolved: ResolvedSessionStatus[] = [];
    const bgResolved: ResolvedSessionStatus[] = [];
    let activeSession: SessionInfo | undefined;
    let activeDismissibleAlerts: DismissedSessionAlerts | undefined;

    for (const session of sessions) {
      const resolved = resolve(session);
      allResolved.push(resolved);
      if (session.id === active) {
        activeSession = session;
        if (resolved.hasUndismissedAlert && resolved.dismissible) {
          activeDismissibleAlerts = resolved.dismissible;
        }
      } else {
        bgResolved.push(resolved);
      }
    }

    return {
      summary: summarizeStatuses(allResolved, translate),
      backgroundSummary: summarizeStatuses(bgResolved, translate),
      activeSession,
      activeDismissibleAlerts,
    };
  }, [list, extra, active, resolve, translate]);
}

/** 在根 App 同步前台会话已读状态，以及浏览器标题与 Favicon 提醒。 */
export function useSessionAlertSync(): void {
  const translate = useT();
  const route = useRoute();
  const { summary, activeSession, activeDismissibleAlerts } = useGlobalSessionSummary();
  const viewedSessionId = route === "agent" ? activeSession?.id : undefined;

  useEffect(() => {
    if (!viewedSessionId) return;
    const markViewed = () => {
      if (!document.hidden) {
        useSessionMeta.getState().markRead(viewedSessionId, activeDismissibleAlerts);
      }
    };
    markViewed();
    document.addEventListener("visibilitychange", markViewed);
    return () => document.removeEventListener("visibilitychange", markViewed);
  }, [viewedSessionId, activeDismissibleAlerts]);

  useEffect(() => {
    if (typeof document === "undefined") return;
    const activeTitle =
      route === "agent" && activeSession?.title?.trim() ? activeSession.title.trim() : null;
    const base = activeTitle ? `${activeTitle} — moc` : "moc";

    let nextTitle = base;
    if (summary.waiting > 0) {
      nextTitle = translate("title.waiting", { n: summary.waiting, rest: base });
    } else if (summary.failed > 0) {
      nextTitle = translate("title.failed", { n: summary.failed, rest: base });
    }
    if (document.title !== nextTitle) {
      document.title = nextTitle;
    }

    const lead = summary.lead;
    const nextHref = lead && lead !== "running" ? FAVICON_BY_LEAD[lead] : DEFAULT_FAVICON_HREF;
    const iconLink =
      document.querySelector<HTMLLinkElement>('link[rel="icon"][type="image/svg+xml"]') ??
      document.querySelector<HTMLLinkElement>('link[rel="icon"]');
    if (iconLink && iconLink.getAttribute("href") !== nextHref) {
      iconLink.setAttribute("href", nextHref);
    }
  }, [route, activeSession?.title, summary.waiting, summary.failed, summary.lead, translate]);
}
