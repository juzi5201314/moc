// 最左侧标签栏：顶部切换顶层页面，底部放设置与会话列表折叠；坐在窗框 chrome 上，不属于任何卡片。

import {
  ImageIcon,
  MessagesSquareIcon,
  PanelLeftIcon,
  PuzzleIcon,
  SettingsIcon,
} from "lucide-react";
import type { ReactNode } from "react";
import { Kbd } from "@/components/common/icon-button";
import { MocLogo } from "@/components/common/moc-logo";
import { settingsDialog } from "@/components/settings/settings-entry";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { type AppRoute, navigate, useRoute } from "@/lib/route";
import { useGlobalSessionSummary } from "@/lib/session-alerts";
import { useNarrow } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { useLayout } from "@/store/layout";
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
  badge?: "waiting" | "error" | "todo" | "unread" | null;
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
                badge === "waiting" ? "bg-warn" : badge === "error" ? "bg-destructive" : "bg-brand",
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

export function AppRail({ hasSidebar }: { hasSidebar: boolean }) {
  const t = useT();
  const route = useRoute();
  const narrow = useNarrow();
  const collapsed = useLayout((state) => state.sidebarCollapsed);
  const overlay = useLayout((state) => state.sidebarOverlay);
  const sidebarShown = narrow ? overlay : !collapsed;
  const { summary, backgroundSummary } = useGlobalSessionSummary();

  // 侧栏折叠或切到其他顶层页面时展示全量状态点；侧栏展开时仅对后台待处理/失败显示状态提示。
  const sessionSummary = route !== "agent" || !sidebarShown ? summary : backgroundSummary;
  const sessionBadge: "waiting" | "error" | "todo" | "unread" | null =
    sessionSummary.lead === "waiting" || sessionSummary.lead === "error"
      ? sessionSummary.lead
      : route !== "agent" || !sidebarShown
        ? sessionSummary.lead === "todo" || sessionSummary.lead === "unread"
          ? sessionSummary.lead
          : null
        : null;
  const sessionTooltip = sessionSummary.tooltip
    ? `${t("sb.sessions")} · ${sessionSummary.tooltip}`
    : t("sb.sessions");
  return (
    <nav
      aria-label={t("rail.label")}
      className="flex w-[52px] shrink-0 flex-col items-center justify-between py-1.5 md:py-0"
    >
      <div className="flex flex-col items-center gap-1">
        <div className="flex h-12 items-center justify-center">
          <button
            type="button"
            aria-label="moc"
            onClick={() => {
              if (narrow) useLayout.getState().setSidebarOverlay(false);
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
              if (narrow) useLayout.getState().setSidebarOverlay(false);
              navigate(tab.route);
            }}
          >
            {tab.icon}
          </RailButton>
        ))}
      </div>
      <div className="flex flex-col items-center gap-1">
        <RailButton
          label={t("sb.settings")}
          preload={settingsDialog.preload}
          onClick={() => openSettings(route === "image" ? "image_playground" : undefined)}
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
