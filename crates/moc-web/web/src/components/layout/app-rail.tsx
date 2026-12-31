// 最左侧标签栏：顶部切换顶层页面，底部放设置与会话列表折叠；坐在窗框 chrome 上，不属于任何卡片。

import {
  ImageIcon,
  MessagesSquareIcon,
  PanelLeftIcon,
  PuzzleIcon,
  RadioTowerIcon,
  SettingsIcon,
  XIcon,
} from "lucide-react";
import type { ReactNode } from "react";
import { IconButton, Kbd } from "@/components/common/icon-button";
import { MocLogo } from "@/components/common/moc-logo";
import { settingsDialog } from "@/components/settings/settings-entry";
import { Button } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { isRemote } from "@/lib/remote-entry";
import { type AppRoute, navigate, useRoute } from "@/lib/route";
import { useGlobalSessionSummary } from "@/lib/session-alerts";
import { useMobile, useNarrow } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { useLayout } from "@/store/layout";
import { useRemote } from "@/store/remote";
import { openSettings } from "@/store/ui";

function RailButton({
  label,
  tooltip,
  shortcut,
  active,
  pressed,
  badge,
  preload,
  onClick,
  children,
}: {
  label: string;
  tooltip?: string;
  shortcut?: string;
  active?: boolean;
  /** 开关型按钮（折叠）：只表达按下态，不是当前页。 */
  pressed?: boolean;
  badge?: "waiting" | "error" | "warning" | "todo" | "unread" | null;
  preload?: () => void;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          aria-label={label}
          aria-current={active ? "page" : undefined}
          aria-pressed={pressed}
          onPointerEnter={preload}
          onFocus={preload}
          onClick={onClick}
          className={cn(
            "relative flex size-9 items-center justify-center rounded-[10px] transition-colors outline-none [&>svg]:size-5",
            active || pressed
              ? "bg-black/[0.07] text-foreground dark:bg-white/[0.09]"
              : "text-muted-foreground hover:bg-black/[0.045] hover:text-foreground dark:hover:bg-white/[0.06]",
          )}
        >
          {children}
          {badge && (
            <span
              data-rail-badge={badge}
              aria-hidden="true"
              className={cn(
                "pointer-events-none absolute top-1.5 right-1.5 size-2 rounded-full ring-2 ring-chrome",
                badge === "waiting" || badge === "warning"
                  ? "bg-warn"
                  : badge === "error"
                    ? "bg-destructive"
                    : "bg-brand",
              )}
            />
          )}
        </button>
      </TooltipTrigger>
      <TooltipContent side="right" className="flex items-center gap-2">
        {tooltip ?? label}
        {shortcut && <Kbd className="border-background/20 text-background/70">{shortcut}</Kbd>}
      </TooltipContent>
    </Tooltip>
  );
}

const TABS: {
  route: AppRoute;
  label: "sb.sessions" | "rail.image" | "sd.plugins";
  icon: ReactNode;
}[] = [
  { route: "agent", label: "sb.sessions", icon: <MessagesSquareIcon /> },
  { route: "image", label: "rail.image", icon: <ImageIcon /> },
  { route: "plugins", label: "sd.plugins", icon: <PuzzleIcon /> },
];

function sessionBadgeOf(
  lead: "waiting" | "error" | "warning" | "todo" | "unread" | "running" | null,
  includeLowPriority: boolean,
): "waiting" | "error" | "warning" | "todo" | "unread" | null {
  if (lead === "waiting" || lead === "error" || lead === "warning") return lead;
  if (includeLowPriority && (lead === "todo" || lead === "unread")) return lead;
  return null;
}

/** 手机端顶栏导航抽屉触发按钮；平板与桌面端保留左侧常驻 AppRail，此处不渲染。 */
export function MobileNavButton({ className }: { className?: string }) {
  const t = useT();
  const mobile = useMobile();
  const { summary } = useGlobalSessionSummary();
  if (!mobile) return null;
  const badge = sessionBadgeOf(summary.lead, true);
  return (
    <div className={cn("relative shrink-0", className)}>
      <IconButton
        label={t("hd.sidebar")}
        size="sm"
        onClick={() => useLayout.getState().toggleSidebar()}
      >
        <PanelLeftIcon />
      </IconButton>
      {badge && (
        <span
          aria-hidden="true"
          className={cn(
            "pointer-events-none absolute top-1 right-1 size-1.5 rounded-full",
            badge === "waiting" || badge === "warning"
              ? "bg-warn"
              : badge === "error"
                ? "bg-destructive"
                : "bg-brand",
          )}
        />
      )}
    </div>
  );
}

export function AppRail({
  hasSidebar,
  inDrawer = false,
  labeled = false,
}: {
  hasSidebar: boolean;
  /** 置于移动端抽屉内时调整内边距与关闭交互，避免重复显示安全区留白。 */
  inDrawer?: boolean;
  /** 无侧栏页面（Plugins / Reports）在移动端抽屉里展开为带文字标签的导航列表。 */
  labeled?: boolean;
}) {
  const t = useT();
  const route = useRoute();
  const narrow = useNarrow();
  const collapsed = useLayout((state) => state.sidebarCollapsed);
  const sharing = useRemote(
    (state) => state.status?.phase === "running" || state.status?.direct.enabled,
  );
  const waiting = useRemote(
    (state) =>
      state.connected && !!(state.status?.direct.pending.length || state.status?.pending.length),
  );
  const overlay = useLayout((state) => state.sidebarOverlay);
  const sidebarShown = narrow ? overlay : !collapsed;
  const { summary, backgroundSummary } = useGlobalSessionSummary();

  // 侧栏折叠或切到其他顶层页面时展示全量状态点；侧栏展开时仅对后台待处理/失败显示状态提示。
  const sessionSummary = route !== "agent" || !sidebarShown ? summary : backgroundSummary;
  const sessionBadge = sessionBadgeOf(sessionSummary.lead, route !== "agent" || !sidebarShown);
  const sessionTooltip = sessionSummary.tooltip
    ? `${t("sb.sessions")} · ${sessionSummary.tooltip}`
    : t("sb.sessions");

  const closeOverlayIfNarrow = () => {
    if (narrow) useLayout.getState().setSidebarOverlay(false);
  };
  const openRemote = () => {
    closeOverlayIfNarrow();
    useRemote.getState().setOpen(true);
  };

  if (labeled) {
    return (
      <nav
        aria-label={t("rail.label")}
        className="flex h-full w-56 flex-col justify-between bg-chrome px-2.5 pt-[max(0.5rem,env(safe-area-inset-top))] pb-[max(0.75rem,env(safe-area-inset-bottom))] pl-[max(0.625rem,env(safe-area-inset-left))]"
      >
        <div className="space-y-1">
          <div className="flex h-11 items-center justify-between px-1.5">
            <button
              type="button"
              aria-label="moc"
              onClick={() => {
                closeOverlayIfNarrow();
                navigate("agent");
              }}
              className="flex items-center gap-2 rounded-lg px-1.5 py-1 text-foreground transition-colors hover:bg-black/[0.045] dark:hover:bg-white/[0.06]"
            >
              <MocLogo className="size-5" />
              <span className="text-sm font-semibold">moc</span>
            </button>
            <IconButton
              label={t("layout.close_sidebar")}
              size="sm"
              onClick={() => useLayout.getState().setSidebarOverlay(false)}
            >
              <XIcon />
            </IconButton>
          </div>
          {TABS.map((tab) => {
            const active = route === tab.route;
            const badge = tab.route === "agent" ? sessionBadge : null;
            return (
              <button
                key={tab.route}
                type="button"
                aria-current={active ? "page" : undefined}
                onClick={() => {
                  closeOverlayIfNarrow();
                  navigate(tab.route);
                }}
                className={cn(
                  "flex h-10 w-full items-center gap-3 rounded-lg px-2.5 text-sm transition-colors [&>svg]:size-5",
                  active
                    ? "bg-black/[0.07] font-medium text-foreground dark:bg-white/[0.09]"
                    : "text-muted-foreground hover:bg-black/[0.045] hover:text-foreground dark:hover:bg-white/[0.06]",
                )}
              >
                <span className="relative flex shrink-0 items-center justify-center [&>svg]:size-5">
                  {tab.icon}
                  {badge && (
                    <span
                      aria-hidden="true"
                      className={cn(
                        "absolute -top-0.5 -right-0.5 size-2 rounded-full ring-2 ring-chrome",
                        badge === "waiting" || badge === "warning"
                          ? "bg-warn"
                          : badge === "error"
                            ? "bg-destructive"
                            : "bg-brand",
                      )}
                    />
                  )}
                </span>
                <span className="truncate">{t(tab.label)}</span>
              </button>
            );
          })}
        </div>
        <div className="flex flex-col gap-1">
          {!isRemote && (
            <Button
              variant="ghost"
              onClick={openRemote}
              className="h-10 w-full justify-start gap-3 px-2.5"
            >
              <RadioTowerIcon data-icon="inline-start" className={cn(sharing && "text-brand")} />
              {t("remote.title")}
              {waiting && <span className="text-xs text-warn">{t("approval.pending")}</span>}
            </Button>
          )}
          <button
            type="button"
            onPointerEnter={settingsDialog.preload}
            onFocus={settingsDialog.preload}
            onClick={() => {
              closeOverlayIfNarrow();
              openSettings(route === "image" ? "image_playground" : undefined);
            }}
            className="flex h-10 w-full items-center gap-3 rounded-lg px-2.5 text-sm text-muted-foreground transition-colors hover:bg-black/[0.045] hover:text-foreground dark:hover:bg-white/[0.06] [&>svg]:size-5"
          >
            <SettingsIcon />
            <span className="truncate">{t("sb.settings")}</span>
          </button>
        </div>
      </nav>
    );
  }

  return (
    <nav
      aria-label={t("rail.label")}
      className={cn(
        "flex w-[52px] shrink-0 flex-col items-center justify-between",
        inDrawer
          ? "border-r border-border-subtle pt-[max(0.25rem,env(safe-area-inset-top))] pb-[max(0.5rem,env(safe-area-inset-bottom))] pl-[env(safe-area-inset-left)]"
          : "py-1.5 md:py-0",
      )}
    >
      <div className="flex flex-col items-center gap-1">
        <div className="flex h-12 items-center justify-center">
          <button
            type="button"
            aria-label="moc"
            onClick={() => {
              closeOverlayIfNarrow();
              navigate("agent");
            }}
            className="flex size-9 items-center justify-center rounded-[10px] text-foreground transition-colors outline-none hover:bg-black/[0.045] focus-visible:bg-black/[0.045] dark:hover:bg-white/[0.06] dark:focus-visible:bg-white/[0.06]"
          >
            <MocLogo className="size-5" />
          </button>
        </div>
        {TABS.map((tab) => (
          <RailButton
            key={tab.route}
            label={t(tab.label)}
            tooltip={tab.route === "agent" ? sessionTooltip : undefined}
            badge={tab.route === "agent" ? sessionBadge : null}
            active={route === tab.route}
            onClick={() => {
              closeOverlayIfNarrow();
              navigate(tab.route);
            }}
          >
            {tab.icon}
          </RailButton>
        ))}
      </div>
      <div className="flex flex-col items-center gap-1">
        {!isRemote && (
          <RailButton
            label={t("remote.title")}
            badge={waiting ? "waiting" : null}
            tooltip={waiting ? t("approval.verify") : sharing ? t("remote.running") : undefined}
            onClick={openRemote}
          >
            <RadioTowerIcon className={cn(sharing && "text-brand")} />
          </RailButton>
        )}
        <RailButton
          label={t("sb.settings")}
          preload={settingsDialog.preload}
          onClick={() => {
            closeOverlayIfNarrow();
            openSettings(route === "image" ? "image_playground" : undefined);
          }}
        >
          <SettingsIcon />
        </RailButton>
        {hasSidebar && (
          <RailButton
            label={sidebarShown ? t("layout.close_sidebar") : t("hd.sidebar")}
            shortcut="Ctrl B"
            pressed={sidebarShown}
            onClick={() => useLayout.getState().toggleSidebar()}
          >
            <PanelLeftIcon />
          </RailButton>
        )}
      </div>
    </nav>
  );
}
