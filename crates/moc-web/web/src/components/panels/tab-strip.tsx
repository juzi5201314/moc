// 统一标签条：h-12 对齐全站顶栏基线，主操作克制降噪；
// 基于 @dnd-kit 实现组内排序与跨组移动，支持预览/固定、脏标记、中键关闭、右键菜单、
// 边缘渐隐、按需溢出搜索下拉，并将分屏/快捷操作收纳进面板更多菜单。

import { useDroppable } from "@dnd-kit/core";
import { horizontalListSortingStrategy, SortableContext, useSortable } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import {
  ChevronDownIcon,
  Maximize2Icon,
  Minimize2Icon,
  MoreHorizontalIcon,
  PanelRightIcon,
  PinIcon,
  PlusIcon,
  XIcon,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { ExplorerToggle } from "@/components/panels/explorer";
import { useTabMeta } from "@/components/panels/registry";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from "@/components/ui/command";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { useT } from "@/lib/i18n";
import { useMobile } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { expandTo, setFileRoot } from "@/store/files";
import { type GroupId, type PanelTab, selectSessionPanel, usePanel } from "@/store/panel";
import {
  openNewTerminalTab,
  requestCloseAllTabs,
  requestCloseOtherTabs,
  requestClosePanelTab,
  requestCloseTabsToRight,
  terminateTerminalTab,
} from "@/store/panel-actions";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";

const TAB_BASE =
  "group/tab relative inline-flex h-8 max-w-48 shrink-0 cursor-default select-none items-center gap-2 rounded-lg px-2.5 text-ui transition-colors";

/**
 * 标签条横向滚动管理：
 * 1. 两端被裁切时提供边缘渐隐与溢出标志；
 * 2. 宽度不足时动态将当前选中标签居中（切标签平滑过渡，拖拽调宽时实时紧跟居中）；
 * 3. 鼠标悬停标签条时支持滚轮横向平移，查看左右两侧被遮挡的标签。
 */
function useTabStripScroll(activeKey: string | null, tabOrderKey: string, centerNonce: number) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const tabElsRef = useRef<Map<string, HTMLDivElement>>(new Map());
  const activeKeyRef = useRef<string | null>(activeKey);
  activeKeyRef.current = activeKey;

  const [fade, setFade] = useState({ start: false, end: false });
  const mountedRef = useRef(false);

  const registerTab = useCallback((key: string, node: HTMLDivElement | null) => {
    if (node) tabElsRef.current.set(key, node);
    else tabElsRef.current.delete(key);
  }, []);

  const updateFade = useCallback(() => {
    const node = scrollRef.current;
    if (!node) return;
    const start = node.scrollLeft > 1;
    const end = node.scrollLeft + node.clientWidth < node.scrollWidth - 1;
    setFade((prev) => (prev.start === start && prev.end === end ? prev : { start, end }));
  }, []);

  const centerActive = useCallback((smooth: boolean) => {
    const container = scrollRef.current;
    const key = activeKeyRef.current;
    if (!container || !key) return;
    const tabEl = tabElsRef.current.get(key);
    if (!tabEl) return;
    const maxScroll = Math.max(0, container.scrollWidth - container.clientWidth);
    if (maxScroll <= 0) {
      if (container.scrollLeft !== 0) container.scrollLeft = 0;
      return;
    }
    const containerRect = container.getBoundingClientRect();
    const tabRect = tabEl.getBoundingClientRect();
    const tabCenter =
      container.scrollLeft + (tabRect.left - containerRect.left) + tabRect.width / 2;
    const target = Math.max(0, Math.min(maxScroll, tabCenter - container.clientWidth / 2));
    if (Math.abs(container.scrollLeft - target) < 0.5) return;
    const reduced =
      typeof window !== "undefined" &&
      window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    if (smooth && !reduced && typeof container.scrollTo === "function") {
      container.scrollTo({ left: target, behavior: "smooth" });
    } else {
      container.scrollLeft = target;
    }
  }, []);

  useEffect(() => {
    const container = scrollRef.current;
    const content = contentRef.current;
    if (!container) return;

    let prevClientWidth = container.clientWidth;

    const onResize = () => {
      const nextWidth = container.clientWidth;
      const widthChanged = Math.abs(nextWidth - prevClientWidth) >= 0.5;
      prevClientWidth = nextWidth;
      // 面板宽窄变化时即时更新居中，避免连续拖拽帧中 smooth 动画相互打断。
      if (widthChanged) centerActive(false);
      updateFade();
    };

    const onWheel = (event: WheelEvent) => {
      if (event.ctrlKey) return;
      if (container.scrollWidth <= container.clientWidth + 1) return;
      const delta = Math.abs(event.deltaX) >= Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
      if (delta === 0) return;
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? container.clientWidth : 1;
      event.preventDefault();
      container.scrollLeft += delta * unit;
      updateFade();
    };

    updateFade();
    const observer = new ResizeObserver(onResize);
    observer.observe(container);
    if (content) observer.observe(content);
    container.addEventListener("scroll", updateFade, { passive: true });
    container.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      observer.disconnect();
      container.removeEventListener("scroll", updateFade);
      container.removeEventListener("wheel", onWheel);
    };
  }, [centerActive, updateFade]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: tabOrderKey 与 centerNonce 变化时需重算居中与渐隐
  useEffect(() => {
    const smooth = mountedRef.current;
    mountedRef.current = true;
    centerActive(smooth);
    updateFade();
  }, [activeKey, tabOrderKey, centerNonce, centerActive, updateFade]);

  const mask =
    fade.start && fade.end
      ? "[mask-image:linear-gradient(to_right,transparent,black_1.25rem,black_calc(100%-1.25rem),transparent)]"
      : fade.start
        ? "[mask-image:linear-gradient(to_right,transparent,black_1.25rem)]"
        : fade.end
          ? "[mask-image:linear-gradient(to_right,black_calc(100%-1.25rem),transparent)]"
          : undefined;
  return { scrollRef, contentRef, registerTab, mask, overflowing: fade.start || fade.end };
}

function SortableTab({
  sessionId,
  groupId,
  tab,
  active,
  groupFocused,
  split,
  registerTab,
  onActivate,
  onSelectTab,
}: {
  sessionId: string;
  groupId: GroupId;
  tab: PanelTab;
  active: boolean;
  groupFocused: boolean;
  split: "none" | "vertical";
  registerTab: (key: string, node: HTMLDivElement | null) => void;
  onActivate: () => void;
  onSelectTab?: () => void;
}) {
  const t = useT();
  const meta = useTabMeta(sessionId, tab.ref);
  const { attributes, listeners, setNodeRef, transform, transition, isDragging } = useSortable({
    id: tab.key,
    data: { groupId, tab },
  });

  const style = {
    transform: CSS.Translate.toString(transform),
    transition,
  };

  const reveal = () => {
    if (!meta.revealTarget) return;
    const panel = usePanel.getState();
    panel.setExplorer(sessionId, "files");
    if (meta.revealTarget.kind === "fs") {
      setFileRoot(sessionId, "workspace");
      const cwd =
        sessionId === "draft-session"
          ? (useSessions.getState().draftSession?.cwd ?? "")
          : (useTranscript.getState().bySession[sessionId]?.info.cwd ?? "");
      expandTo(sessionId, { kind: "workspace", cwd }, meta.revealTarget.path);
    } else {
      setFileRoot(sessionId, "session");
      expandTo(sessionId, { kind: "session", sessionId }, meta.revealTarget.uri);
    }
  };

  const otherGroup: GroupId = groupId === "primary" ? "secondary" : "primary";

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        {/* biome-ignore lint/a11y/noStaticElementInteractions lint/a11y/useKeyWithClickEvents: dnd-kit sortable 节点需承载中键关闭与双击转正 */}
        <div
          ref={(node) => {
            setNodeRef(node);
            registerTab(tab.key, node);
          }}
          style={style}
          title={meta.tooltip}
          {...attributes}
          {...listeners}
          onClick={() => {
            usePanel.getState().activateTab(sessionId, tab.key);
            onActivate();
            onSelectTab?.();
          }}
          onDoubleClick={() => {
            usePanel.getState().promotePreview(sessionId, tab.key);
            onSelectTab?.();
          }}
          onAuxClick={(event) => {
            if (event.button === 1) {
              event.preventDefault();
              requestClosePanelTab(sessionId, tab.key);
            }
          }}
          className={cn(
            TAB_BASE,
            active
              ? groupFocused
                ? "bg-accent font-medium text-foreground"
                : "bg-accent/55 text-muted-foreground"
              : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
            tab.preview && "italic",
            isDragging && "opacity-35",
          )}
        >
          {meta.icon}
          {/* 斜体预览末字母右倾会超出 inline box，留 2px 右内边距避免 overflow:hidden 削掉尾字符。 */}
          <span
            className={cn(
              "min-w-0 truncate",
              tab.preview && "pr-0.5",
              meta.muted && "text-text-tertiary",
            )}
          >
            {meta.title}
          </span>
          {meta.badge}
          <span className="relative -mr-0.5 flex size-4 shrink-0 items-center justify-center">
            {tab.pinned ? (
              <button
                type="button"
                aria-label={t("panel.unpin")}
                onPointerDown={(event) => event.stopPropagation()}
                onClick={(event) => {
                  event.stopPropagation();
                  usePanel.getState().togglePinTab(sessionId, tab.key);
                }}
                className="flex size-4 items-center justify-center rounded text-text-tertiary hover:text-foreground"
              >
                <PinIcon className="size-3" />
              </button>
            ) : (
              <>
                {meta.dirty && (
                  <span className="size-1.5 rounded-full bg-brand transition-opacity group-hover/tab:opacity-0" />
                )}
                <button
                  type="button"
                  aria-label={t("common.close")}
                  onPointerDown={(event) => event.stopPropagation()}
                  onClick={(event) => {
                    event.stopPropagation();
                    requestClosePanelTab(sessionId, tab.key);
                  }}
                  className={cn(
                    "absolute inset-0 flex items-center justify-center rounded text-text-tertiary transition-opacity hover:text-foreground",
                    meta.dirty
                      ? "opacity-0 group-hover/tab:opacity-100"
                      : active
                        ? "opacity-45 hover:opacity-100"
                        : "opacity-0 group-hover/tab:opacity-100",
                  )}
                >
                  <XIcon className="size-3" />
                </button>
              </>
            )}
          </span>
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent className="w-48">
        {tab.preview && (
          <ContextMenuItem onSelect={() => usePanel.getState().promotePreview(sessionId, tab.key)}>
            {t("panel.keep_open")}
          </ContextMenuItem>
        )}
        <ContextMenuItem onSelect={() => usePanel.getState().togglePinTab(sessionId, tab.key)}>
          {tab.pinned ? t("panel.unpin") : t("panel.pin")}
        </ContextMenuItem>
        {split === "vertical" ? (
          <ContextMenuItem
            onSelect={() => usePanel.getState().moveTabToGroup(sessionId, tab.key, otherGroup)}
          >
            {groupId === "primary" ? t("panel.move_bottom") : t("panel.move_top")}
          </ContextMenuItem>
        ) : (
          <ContextMenuItem onSelect={() => usePanel.getState().splitDown(sessionId, tab.key)}>
            {t("panel.split_down")}
          </ContextMenuItem>
        )}
        {(meta.copyText || meta.revealTarget) && <ContextMenuSeparator />}
        {meta.copyText && (
          <ContextMenuItem
            onSelect={() => {
              if (meta.copyText) {
                void navigator.clipboard.writeText(meta.copyText);
                toast.success(t("th.copied"));
              }
            }}
          >
            {t("sb.copy_path")}
          </ContextMenuItem>
        )}
        {meta.revealTarget && (
          <ContextMenuItem onSelect={reveal}>{t("panel.reveal_explorer")}</ContextMenuItem>
        )}
        {tab.ref.kind === "terminal" && (
          <>
            <ContextMenuSeparator />
            <ContextMenuItem
              className="text-destructive"
              onSelect={() => {
                if (tab.ref.kind === "terminal") terminateTerminalTab(sessionId, tab.ref.ptyId);
              }}
            >
              {t("panel.terminate_term")}
            </ContextMenuItem>
          </>
        )}
        <ContextMenuSeparator />
        <ContextMenuItem onSelect={() => requestClosePanelTab(sessionId, tab.key)}>
          {t("panel.close")}
        </ContextMenuItem>
        <ContextMenuItem onSelect={() => requestCloseOtherTabs(sessionId, groupId, tab.key)}>
          {t("panel.close_others")}
        </ContextMenuItem>
        <ContextMenuItem onSelect={() => requestCloseTabsToRight(sessionId, groupId, tab.key)}>
          {t("panel.close_right")}
        </ContextMenuItem>
        <ContextMenuItem onSelect={() => requestCloseAllTabs(sessionId, groupId)}>
          {t("panel.close_all")}
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

/** 拖动悬浮层渲染的标签影子。 */
export function TabDragOverlay({ sessionId, tab }: { sessionId: string; tab: PanelTab }) {
  const meta = useTabMeta(sessionId, tab.ref);
  return (
    <div
      className={cn(
        TAB_BASE,
        "bg-popover text-foreground shadow-[var(--elevation-popover)]",
        tab.preview && "italic",
      )}
    >
      {meta.icon}
      <span className={cn("min-w-0 truncate", tab.preview && "pr-0.5")}>{meta.title}</span>
      {meta.badge}
    </div>
  );
}

function OverflowItem({
  sessionId,
  tab,
  active,
  onDone,
}: {
  sessionId: string;
  tab: PanelTab;
  active: boolean;
  onDone: () => void;
}) {
  const t = useT();
  const meta = useTabMeta(sessionId, tab.ref);
  return (
    <CommandItem
      value={`${meta.title} ${meta.tooltip} ${tab.key}`}
      onSelect={() => {
        usePanel.getState().activateTab(sessionId, tab.key);
        onDone();
      }}
      className="group/ov flex h-8 items-center gap-2 rounded-md px-2 text-ui"
    >
      {meta.icon}
      <span
        className={cn(
          "min-w-0 flex-1 truncate",
          active && "font-medium",
          tab.preview && "pr-0.5 italic",
        )}
      >
        {meta.title}
      </span>
      {meta.dirty && <span className="size-1.5 shrink-0 rounded-full bg-brand" />}
      {!tab.pinned && (
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={(event) => {
            event.stopPropagation();
            requestClosePanelTab(sessionId, tab.key);
          }}
          className="flex size-5 shrink-0 items-center justify-center rounded text-text-tertiary opacity-0 transition-opacity group-hover/ov:opacity-100 hover:text-foreground"
        >
          <XIcon className="size-3" />
        </button>
      )}
    </CommandItem>
  );
}

function TabsOverflowButton({
  sessionId,
  tabs,
  activeKey,
  size,
  onSelectTab,
}: {
  sessionId: string;
  tabs: PanelTab[];
  activeKey: string | null;
  size: "xs" | "sm";
  onSelectTab?: () => void;
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <span>
          <IconButton label={t("panel.all_tabs")} size={size} active={open}>
            <ChevronDownIcon />
          </IconButton>
        </span>
      </PopoverTrigger>
      <PopoverContent align="end" sideOffset={6} className="w-64 p-0">
        <Command>
          <CommandInput placeholder={t("panel.search_tabs")} className="h-8 text-ui" />
          <CommandList className="max-h-72 p-1">
            <CommandEmpty className="py-6 text-center text-xs text-text-tertiary">
              {t("nt.empty")}
            </CommandEmpty>
            <CommandGroup>
              {tabs.map((tab) => (
                <OverflowItem
                  key={tab.key}
                  sessionId={sessionId}
                  tab={tab}
                  active={tab.key === activeKey}
                  onDone={() => {
                    setOpen(false);
                    onSelectTab?.();
                  }}
                />
              ))}
            </CommandGroup>
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
  );
}

/** 面板布局与快捷操作菜单：集合分屏、快速打开、新建终端与标签管理。 */
function PanelActionsMenu({
  sessionId,
  split,
  hasTabs,
  onSelectTab,
}: {
  sessionId: string;
  split: "none" | "vertical";
  hasTabs: boolean;
  onSelectTab?: () => void;
}) {
  const t = useT();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <span>
          <IconButton label={t("sb.more")} size="sm">
            <MoreHorizontalIcon />
          </IconButton>
        </span>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-48">
        <DropdownMenuItem
          onSelect={() => {
            if (split === "vertical") usePanel.getState().mergeSplit(sessionId);
            else usePanel.getState().splitDown(sessionId);
            onSelectTab?.();
          }}
        >
          {split === "vertical" ? t("panel.merge_split") : t("panel.split_down")}
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={() => useUi.getState().set({ quickOpen: true })}>
          <span className="flex-1">{t("nt.quick_open")}</span>
          <span className="font-mono text-2xs text-text-tertiary">Ctrl P</span>
        </DropdownMenuItem>
        <DropdownMenuItem
          onSelect={() => {
            void openNewTerminalTab(sessionId);
            onSelectTab?.();
          }}
        >
          <span className="flex-1">{t("insp.terminal")}</span>
          <span className="font-mono text-2xs text-text-tertiary">Ctrl `</span>
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem onSelect={() => usePanel.getState().setExplorer(sessionId, "files")}>
          {t("insp.files")}
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => usePanel.getState().setExplorer(sessionId, "changes")}>
          {t("insp.changes")}
        </DropdownMenuItem>
        {hasTabs && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem onSelect={() => requestCloseAllTabs(sessionId, "primary")}>
              {t("panel.close_all")}
            </DropdownMenuItem>
          </>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function TabStrip({
  sessionId,
  groupId,
  isDropTarget,
  explorerCovering = false,
  onSelectTab,
}: {
  sessionId: string;
  groupId: GroupId;
  isDropTarget: boolean;
  /** 窄面板下 Explorer 正覆盖下方主体时，点 `+` 应直接露出 Launcher 而非将其关闭。 */
  explorerCovering?: boolean;
  /** 窄面板切换态下，点选或新建标签时顺手收起 Explorer 回到内容视图。 */
  onSelectTab?: () => void;
}) {
  const t = useT();
  const mobile = useMobile();
  const panel = usePanel((state) => selectSessionPanel(state, sessionId));
  const group = panel.groups[groupId];
  const isPrimary = groupId === "primary";
  const groupFocused = panel.split !== "vertical" || panel.focusedGroup === groupId;
  const { setNodeRef } = useDroppable({ id: `group:${groupId}`, data: { groupId } });
  const activeTabKey = group.launcher ? null : group.active;
  const tabOrderKey = group.tabs.map((item) => item.key).join("|");
  const [centerNonce, setCenterNonce] = useState(0);
  const requestCenter = useCallback(() => setCenterNonce((value) => value + 1), []);
  const strip = useTabStripScroll(activeTabKey, tabOrderKey, centerNonce);
  const middleRef = useRef<HTMLDivElement>(null);
  const showOverflow = strip.overflowing || group.tabs.length >= 4;
  const showAddButton = !isPrimary || group.tabs.length > 0 || explorerCovering;
  const btnSize = isPrimary ? "sm" : "xs";

  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: 双击标签条空白处切换最大化
    <div
      ref={setNodeRef}
      onMouseDown={() => usePanel.getState().focusGroup(sessionId, groupId)}
      onDoubleClick={(event) => {
        if (
          isPrimary &&
          (event.target === event.currentTarget ||
            event.target === middleRef.current ||
            event.target === strip.scrollRef.current ||
            event.target === strip.contentRef.current)
        ) {
          usePanel.getState().setMaximized(sessionId);
        }
      }}
      className={cn(
        "flex shrink-0 items-center px-3 transition-colors",
        isPrimary ? "h-12 gap-1.5" : "h-10 gap-1 border-t border-border-subtle",
        isDropTarget && "bg-accent/50",
      )}
    >
      {isPrimary && <ExplorerToggle sessionId={sessionId} />}

      {/* 标签流与 `+`：未溢出时 `+` 自然紧贴末标签，溢出时自动固定在滚动区右缘。 */}
      <div ref={middleRef} className="flex min-w-0 flex-1 items-center gap-1">
        <div
          ref={strip.scrollRef}
          data-slot="tab-strip-scroll"
          className={cn(
            "flex min-w-0 max-w-full items-center overflow-x-auto overscroll-x-contain [scrollbar-width:none]",
            strip.mask,
          )}
        >
          <div ref={strip.contentRef} className="flex w-max items-center gap-1">
            <SortableContext
              items={group.tabs.map((item) => item.key)}
              strategy={horizontalListSortingStrategy}
            >
              {group.tabs.map((tab) => (
                <SortableTab
                  key={tab.key}
                  sessionId={sessionId}
                  groupId={groupId}
                  tab={tab}
                  active={activeTabKey === tab.key}
                  groupFocused={groupFocused}
                  split={panel.split}
                  registerTab={strip.registerTab}
                  onActivate={requestCenter}
                  onSelectTab={onSelectTab}
                />
              ))}
            </SortableContext>
          </div>
        </div>

        {showAddButton && (
          <IconButton
            label={t("nt.open")}
            size={btnSize}
            active={group.launcher}
            className="shrink-0"
            onClick={() => {
              if (explorerCovering && group.launcher) {
                usePanel.getState().openLauncher(sessionId, groupId);
              } else {
                usePanel.getState().toggleLauncher(sessionId, groupId);
              }
              onSelectTab?.();
            }}
          >
            <PlusIcon />
          </IconButton>
        )}

        {showOverflow && (
          <TabsOverflowButton
            sessionId={sessionId}
            tabs={group.tabs}
            activeKey={activeTabKey}
            size={btnSize}
            onSelectTab={() => {
              requestCenter();
              onSelectTab?.();
            }}
          />
        )}
      </div>

      {/* 窗口控制区：与主舞台顶栏右端对称，仅放 3 个安静按钮。 */}
      <div className="flex shrink-0 items-center gap-0.5">
        {isPrimary ? (
          <>
            {!mobile && (
              <IconButton
                label={panel.maximized ? t("panel.restore") : t("panel.maximize")}
                size="sm"
                active={panel.maximized}
                onClick={() => usePanel.getState().setMaximized(sessionId)}
              >
                {panel.maximized ? <Minimize2Icon /> : <Maximize2Icon />}
              </IconButton>
            )}
            <PanelActionsMenu
              sessionId={sessionId}
              split={panel.split}
              hasTabs={group.tabs.length > 0}
              onSelectTab={onSelectTab}
            />
            <IconButton
              label={t("insp.close")}
              shortcut="Alt R"
              size="sm"
              onClick={() => usePanel.getState().setOpen(sessionId, false)}
            >
              <PanelRightIcon />
            </IconButton>
          </>
        ) : (
          <IconButton
            label={t("panel.merge_split")}
            size="xs"
            onClick={() => usePanel.getState().mergeSplit(sessionId)}
          >
            <XIcon />
          </IconButton>
        )}
      </div>
    </div>
  );
}
