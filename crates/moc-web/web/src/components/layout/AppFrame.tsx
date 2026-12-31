// 三栏骨架：会话侧栏、主舞台与检查区拼成一张内嵌窗框。
// 窄窗口下侧栏与检查面板都改成浮层，主舞台保持完整宽度；检查面板支持最大化覆盖主舞台。

import { AnimatePresence, m } from "motion/react";
import { type PointerEvent, type ReactNode, useEffect, useRef, useState } from "react";
import {
  EASE_OUT_EXPO,
  EASE_STANDARD,
  MOTION_PANEL,
  MOTION_PANEL_EXIT,
} from "@/components/common/motion";
import { useT } from "@/lib/i18n";
import { useMobile, useNarrow } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { RIGHTBAR_MIN, SIDEBAR_DEFAULT, useLayout } from "@/store/layout";
import { AppRail } from "./app-rail";

type AppFrameProps = {
  /** 不传时只有主舞台（如插件页），标签栏不显示折叠按钮。 */
  sidebar?: ReactNode;
  main: ReactNode;
  rightbar: ReactNode;
  /** 右侧检查面板是否打开（由调用方按会话传入）。 */
  rightbarOpen?: boolean;
  /** 右侧检查面板是否处于最大化状态。 */
  rightbarMaximized?: boolean;
  onCloseRightbar?: () => void;
  onRestoreRightbar?: () => void;
  /** 主舞台当前展示的对象（会话、视图）；窄窗口下它一变就收起侧栏浮层，点选后直接露出结果。 */
  location?: string;
};

/** 部分浏览器弹出键盘时只缩小并平移可视视口，布局视口仍然保持原高。 */
function followVisualViewport(frame: HTMLDivElement | null) {
  const viewport = window.visualViewport;
  if (!frame || !viewport) return;

  const sync = () => {
    // 浏览器已调整布局或用户正在双指缩放时，交回原生视口布局。
    if (viewport.scale !== 1 || viewport.height >= window.innerHeight) {
      frame.style.removeProperty("--moc-viewport-height");
      frame.style.removeProperty("top");
      return;
    }
    frame.style.setProperty("--moc-viewport-height", `${viewport.height}px`);
    frame.style.top = `${viewport.offsetTop}px`;
  };
  sync();
  viewport.addEventListener("resize", sync);
  viewport.addEventListener("scroll", sync);
  window.addEventListener("resize", sync);
  return () => {
    viewport.removeEventListener("resize", sync);
    viewport.removeEventListener("scroll", sync);
    window.removeEventListener("resize", sync);
  };
}

/** 列宽拖拽柄：只在指针按下期间跟踪，松开即提交。 */
function ResizeHandle({
  side,
  width,
  onResize,
  onResizingChange,
}: {
  side: "left" | "right";
  width: number;
  onResize: (width: number) => void;
  onResizingChange?: (dragging: boolean) => void;
}) {
  const start = useRef<{ x: number; width: number } | null>(null);
  const [dragging, setDragging] = useState(false);

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    event.preventDefault();
    event.currentTarget.setPointerCapture(event.pointerId);
    start.current = { x: event.clientX, width };
    setDragging(true);
    onResizingChange?.(true);
  };
  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (!start.current) return;
    const delta = event.clientX - start.current.x;
    onResize(start.current.width + (side === "left" ? delta : -delta));
  };
  const onPointerUp = () => {
    start.current = null;
    setDragging(false);
    onResizingChange?.(false);
  };

  return (
    // biome-ignore lint/a11y/useSemanticElements: 拖拽手柄需要承载指示线与拖动遮罩子元素，<hr> 不能有子节点
    <div
      role="separator"
      aria-orientation="vertical"
      data-resizing={dragging || undefined}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerUp}
      className={cn(
        "group absolute inset-y-0 z-30 w-2 cursor-col-resize",
        side === "left" ? "-right-1" : "-left-1.5",
      )}
    >
      <div
        className={cn(
          "mx-auto w-px transition-colors",
          side === "right" ? "my-3 h-[calc(100%-1.5rem)] rounded-full" : "h-full",
          dragging ? "bg-foreground/20" : "bg-transparent group-hover:bg-border-strong",
        )}
      />
      {dragging && <div className="fixed inset-0 z-50 cursor-col-resize" />}
    </div>
  );
}

function isEditableFocus(): boolean {
  const active = document.activeElement;
  if (!(active instanceof HTMLElement)) return false;
  if (active.isContentEditable) return true;
  const tag = active.tagName;
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
  // CodeMirror 与 xterm 内部输入框自身消费 Esc，不抢占。
  return Boolean(active.closest(".cm-editor, .xterm"));
}

export function AppFrame({
  sidebar,
  main,
  rightbar,
  rightbarOpen = false,
  rightbarMaximized = false,
  onCloseRightbar,
  onRestoreRightbar,
  location,
}: AppFrameProps) {
  const t = useT();
  const narrow = useNarrow();
  const mobile = useMobile();
  const sidebarCollapsed = useLayout((state) => state.sidebarCollapsed);
  const sidebarOverlay = useLayout((state) => state.sidebarOverlay);
  const sidebarWidth = useLayout((state) => state.sidebarWidth);
  const rightbarWidth = useLayout((state) => state.rightbarWidth);
  const { setSidebarWidth, setRightbarWidth, setSidebarOverlay } = useLayout.getState();
  const [rightbarResizing, setRightbarResizing] = useState(false);

  const sidebarVisible = narrow ? sidebarOverlay : !sidebarCollapsed;
  const maximized = Boolean(rightbar) && rightbarOpen && rightbarMaximized;
  // 按左侧实际占用动态计算右栏上限，宽屏不设死上限、窄桌面屏仍为主舞台保底留出 440px。
  const leftOccupied = 52 + (sidebar && !narrow && sidebarVisible ? sidebarWidth : 0) + 12;
  const rightbarMaxWidth = `max(${RIGHTBAR_MIN}px, calc(100% - ${leftOccupied + 440}px))`;

  // 从窄窗口拉宽时收起浮层，避免回到宽布局后仍盖着一层遮罩。
  useEffect(() => {
    if (!narrow) setSidebarOverlay(false);
  }, [narrow, setSidebarOverlay]);

  const shownLocation = useRef(location);
  useEffect(() => {
    if (shownLocation.current === location) return;
    shownLocation.current = location;
    setSidebarOverlay(false);
  }, [location, setSidebarOverlay]);

  // Esc 优先级：弹窗/菜单 > 窄窗口侧栏浮层 > 最大化恢复 > 窄窗口检查面板浮层。
  const inspectorOverlay = narrow && Boolean(rightbar) && rightbarOpen;
  const sidebarFloating = narrow && (mobile || Boolean(sidebar)) && sidebarOverlay;
  useEffect(() => {
    if (!inspectorOverlay && !sidebarFloating && !maximized) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      if (
        document.querySelector(
          '[data-state="open"]:is([role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"])',
        )
      )
        return;
      if (sidebarFloating) {
        setSidebarOverlay(false);
        return;
      }
      if (maximized && !isEditableFocus()) {
        onRestoreRightbar?.();
        return;
      }
      if (inspectorOverlay && !isEditableFocus()) {
        onCloseRightbar?.();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    inspectorOverlay,
    sidebarFloating,
    maximized,
    onCloseRightbar,
    onRestoreRightbar,
    setSidebarOverlay,
  ]);

  return (
    <div
      ref={followVisualViewport}
      data-moc-app-frame=""
      className="relative flex h-(--moc-viewport-height) w-screen overflow-hidden bg-chrome text-foreground pt-[env(safe-area-inset-top)] md:py-1.5 md:pr-1.5"
    >
      {!mobile && <AppRail hasSidebar={Boolean(sidebar)} />}
      {mobile ? (
        <AnimatePresence initial={false}>
          {sidebarOverlay && (
            <m.button
              key="mobile-sidebar-backdrop"
              type="button"
              aria-label={t("layout.close_sidebar")}
              initial={{ opacity: 0 }}
              animate={{ opacity: 1, transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO } }}
              exit={{
                opacity: 0,
                transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
              }}
              className="fixed inset-0 z-40 bg-black/30 backdrop-blur-[1px]"
              onClick={() => setSidebarOverlay(false)}
            />
          )}
          {sidebarOverlay && (
            <m.aside
              key="mobile-sidebar-drawer"
              initial={{ opacity: 0, x: -20 }}
              animate={{
                opacity: 1,
                x: 0,
                transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO },
              }}
              exit={{
                opacity: 0,
                x: -20,
                transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
              }}
              className={cn(
                "fixed inset-y-0 left-0 z-[45] flex overflow-hidden rounded-r-xl bg-chrome shadow-[var(--elevation-popover)]",
                sidebar ? "max-w-[calc(100%-40px)]" : "max-w-[85vw]",
              )}
            >
              {sidebar ? (
                <>
                  <AppRail hasSidebar inDrawer />
                  <div
                    style={{ width: SIDEBAR_DEFAULT }}
                    className="h-full min-w-0 flex-1 overflow-hidden bg-sidebar pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)]"
                  >
                    {sidebar}
                  </div>
                </>
              ) : (
                <AppRail hasSidebar={false} inDrawer labeled />
              )}
            </m.aside>
          )}
        </AnimatePresence>
      ) : !sidebar ? null : narrow ? (
        <AnimatePresence initial={false}>
          {sidebarVisible && (
            <m.button
              key="sidebar-backdrop"
              type="button"
              aria-label={t("layout.close_sidebar")}
              initial={{ opacity: 0 }}
              animate={{ opacity: 1, transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO } }}
              exit={{
                opacity: 0,
                transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
              }}
              className="fixed inset-y-0 right-0 left-[52px] z-40 bg-black/30 backdrop-blur-[1px]"
              onClick={() => setSidebarOverlay(false)}
            />
          )}
          {sidebarVisible && (
            <m.aside
              key="sidebar-drawer"
              style={{ width: SIDEBAR_DEFAULT }}
              initial={{ opacity: 0, x: -16 }}
              animate={{
                opacity: 1,
                x: 0,
                transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO },
              }}
              exit={{
                opacity: 0,
                x: -16,
                transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
              }}
              className="fixed inset-y-0 left-[52px] z-[45] max-w-[calc(100%-76px)] overflow-hidden rounded-r-xl bg-sidebar shadow-[var(--elevation-popover)]"
            >
              {sidebar}
            </m.aside>
          )}
        </AnimatePresence>
      ) : (
        <aside
          style={{ width: sidebarVisible ? sidebarWidth : 0 }}
          className="relative h-full shrink-0 overflow-visible motion-safe:transition-[width] motion-safe:duration-220 motion-safe:ease-[var(--ease-out-expo)] has-[[data-resizing]]:transition-none"
        >
          {/* 外层裁切盒子随 aside 宽度收缩，避免内层定宽内容在折叠动画期间溢出遮挡主舞台 */}
          <div className="h-full w-full overflow-hidden rounded-l-xl">
            <div
              style={{ width: sidebarWidth }}
              inert={!sidebarVisible}
              className={cn(
                "h-full overflow-hidden motion-safe:transition-opacity motion-safe:duration-160",
                sidebarVisible ? "opacity-100" : "pointer-events-none opacity-0",
              )}
            >
              {sidebar}
            </div>
          </div>
          {sidebarVisible && (
            <ResizeHandle side="left" width={sidebarWidth} onResize={setSidebarWidth} />
          )}
        </aside>
      )}

      {/* 最大化时隐藏而不卸载主舞台，保留对话滚动位置与输入草稿。 */}
      <div
        className={cn(
          "relative flex min-w-0 flex-1 overflow-hidden bg-background md:rounded-r-xl",
          sidebar && !narrow && sidebarVisible ? "border-l border-border" : "md:rounded-l-xl",
          maximized && !narrow && "hidden",
        )}
      >
        <main className="relative flex min-w-0 flex-1 flex-col overflow-hidden">{main}</main>

        <AnimatePresence initial={false}>
          {rightbar && rightbarOpen && narrow && !mobile && (
            <m.button
              key="inspector-backdrop"
              type="button"
              aria-label={t("layout.close_inspector")}
              initial={{ opacity: 0 }}
              animate={{ opacity: 1, transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO } }}
              exit={{
                opacity: 0,
                transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
              }}
              className="absolute inset-0 z-30 bg-black/20"
              onClick={() => onCloseRightbar?.()}
            />
          )}
          {rightbar && rightbarOpen && narrow && (
            <m.aside
              key="inspector-drawer"
              initial={{ opacity: 0, x: 16 }}
              animate={{
                opacity: 1,
                x: 0,
                transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO },
              }}
              exit={{
                opacity: 0,
                x: 16,
                transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
              }}
              className={cn(
                "absolute inset-y-0 right-0 z-40 overflow-hidden bg-background shadow-[var(--elevation-popover)]",
                mobile || maximized
                  ? "w-full pb-[env(safe-area-inset-bottom)]"
                  : "w-[min(560px,94%)] rounded-l-xl",
              )}
            >
              {rightbar}
            </m.aside>
          )}
        </AnimatePresence>
      </div>

      {/* 宽屏检查面板与主舞台同质嵌在 chrome 窗框内，留等宽 6px 呼吸缝；最大化时接管主舞台全部宽度。 */}
      <AnimatePresence initial={false}>
        {rightbar && rightbarOpen && !narrow && (
          <m.aside
            key="desktop-rightbar"
            initial={maximized ? { opacity: 0 } : { width: 0, marginLeft: 0, opacity: 0 }}
            animate={
              maximized
                ? {
                    opacity: 1,
                    width: "auto",
                    marginLeft: sidebar && sidebarVisible ? 6 : 0,
                    transition: { duration: MOTION_PANEL, ease: EASE_OUT_EXPO },
                  }
                : {
                    opacity: 1,
                    width: rightbarWidth,
                    marginLeft: 6,
                    transition: rightbarResizing
                      ? { duration: 0 }
                      : { duration: MOTION_PANEL, ease: EASE_OUT_EXPO },
                  }
            }
            exit={
              maximized
                ? {
                    opacity: 0,
                    transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
                  }
                : {
                    width: 0,
                    marginLeft: 0,
                    opacity: 0,
                    transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
                  }
            }
            style={maximized ? undefined : { maxWidth: rightbarMaxWidth }}
            className={cn(
              "relative h-full overflow-visible rounded-xl bg-background",
              maximized ? "min-w-0 flex-1" : "shrink-0",
            )}
          >
            {!maximized && (
              <ResizeHandle
                side="right"
                width={rightbarWidth}
                onResize={setRightbarWidth}
                onResizingChange={setRightbarResizing}
              />
            )}
            <div className="h-full w-full overflow-hidden rounded-xl">{rightbar}</div>
          </m.aside>
        )}
      </AnimatePresence>
    </div>
  );
}
