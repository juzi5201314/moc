// 右侧检查工作台：h-12 全宽主顶栏（与左栏、主舞台严丝合缝对齐）+ 下方 Explorer 与多标签内容组。
// 宽面板（≥660px）左树右内容舒展并排；窄面板（<660px）Explorer 整洁全宽切换，零遮罩零重头。

import {
  type CollisionDetection,
  closestCenter,
  DndContext,
  type DragEndEvent,
  type DragOverEvent,
  DragOverlay,
  type DragStartEvent,
  MouseSensor,
  pointerWithin,
  TouchSensor,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import { AnimatePresence, m } from "motion/react";
import { useEffect, useRef, useState } from "react";
import { ErrorBoundary } from "@/components/common/error-boundary";
import {
  EASE_OUT_EXPO,
  EASE_STANDARD,
  MOTION_PANEL,
  MOTION_PANEL_EXIT,
} from "@/components/common/motion";
import { ExplorerDrawer, ExplorerResizer } from "@/components/panels/explorer";
import { LauncherTab } from "@/components/panels/launcher-tab";
import { TabContent } from "@/components/panels/registry";
import { TabDragOverlay, TabStrip } from "@/components/panels/tab-strip";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable";
import { clearEditorRequest, useFiles } from "@/store/files";
import { useLayout } from "@/store/layout";
import { type GroupId, type PanelTab, selectSessionPanel, usePanel } from "@/store/panel";

/** 面板宽度达到此值时 Explorer 与内容区并排展示（保证树与编辑区双向舒展）；更窄时整洁全宽切换。 */
const WIDE_EXPLORER_MIN = 660;

/** 指针落点优先（跨组拖向空白标签条时也能准确命中），回退最近中心点。 */
const collisionDetection: CollisionDetection = (args) => {
  const hits = pointerWithin(args);
  return hits.length > 0 ? hits : closestCenter(args);
};

function groupFromOverId(
  overId: string,
  panel: ReturnType<typeof selectSessionPanel>,
): GroupId | null {
  if (overId === "group:primary") return "primary";
  if (overId === "group:secondary") return "secondary";
  if (panel.groups.primary.tabs.some((item) => item.key === overId)) return "primary";
  if (panel.groups.secondary.tabs.some((item) => item.key === overId)) return "secondary";
  return null;
}

export function InspectorPanel({ sessionId }: { sessionId: string }) {
  const panel = usePanel((state) => selectSessionPanel(state, sessionId));
  const treeWidth = useLayout((state) => state.filesTreeWidth);
  const hostRef = useRef<HTMLDivElement>(null);
  const [wide, setWide] = useState(false);
  const [explorerResizing, setExplorerResizing] = useState(false);

  useEffect(() => {
    const node = hostRef.current;
    if (!node) return;
    const observer = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      setWide(width >= WIDE_EXPLORER_MIN);
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  // 窄面板下从外部入口（对话文件引用、/jobs、/btw、Ctrl+`、Ctrl+P 等）打开或切换标签时，
  // 自动收起全宽 Explorer 直接露出内容，避免标签开了却还停在文件树里。
  const focused = panel.groups[panel.focusedGroup];
  const editorRequested = useFiles((state) => state.bySession[sessionId]?.editorRequested);
  const activeSignature = `${panel.focusedGroup}:${focused.active ?? ""}:${focused.launcher ? "1" : "0"}`;
  const prevSig = useRef(activeSignature);
  useEffect(() => {
    if (!editorRequested && prevSig.current === activeSignature) return;
    prevSig.current = activeSignature;
    if (editorRequested) clearEditorRequest(sessionId);
    if (wide || panel.explorer === null || (!focused.active && !focused.launcher)) return;
    // 收起后重开时，首帧的 ResizeObserver 可能还没报告并排布局的宽度。
    if ((hostRef.current?.clientWidth ?? 0) < WIDE_EXPLORER_MIN) {
      usePanel.getState().setExplorer(sessionId, null);
    }
  }, [
    activeSignature,
    editorRequested,
    wide,
    panel.explorer,
    focused.active,
    focused.launcher,
    sessionId,
  ]);

  // @dnd-kit 拖放状态：鼠标走 MouseSensor，触屏走延迟 TouchSensor，避免劫持标签条的横向触控滚动。
  const sensors = useSensors(
    useSensor(MouseSensor, { activationConstraint: { distance: 6 } }),
    useSensor(TouchSensor, { activationConstraint: { delay: 180, tolerance: 5 } }),
  );
  const [dragging, setDragging] = useState<{ tab: PanelTab; fromGroup: GroupId } | null>(null);
  const [overGroup, setOverGroup] = useState<GroupId | null>(null);

  const onDragStart = (event: DragStartEvent) => {
    const data = event.active.data.current as { groupId?: GroupId; tab?: PanelTab } | undefined;
    if (!data?.groupId || !data.tab) return;
    setDragging({ tab: data.tab, fromGroup: data.groupId });
    if (data.tab.preview) usePanel.getState().promotePreview(sessionId, data.tab.key);
  };

  const onDragOver = (event: DragOverEvent) => {
    if (!event.over) {
      setOverGroup(null);
      return;
    }
    const current = selectSessionPanel(usePanel.getState(), sessionId);
    setOverGroup(groupFromOverId(String(event.over.id), current));
  };

  const onDragEnd = (event: DragEndEvent) => {
    const activeData = event.active.data.current as
      | { groupId?: GroupId; tab?: PanelTab }
      | undefined;
    const over = event.over;
    setDragging(null);
    setOverGroup(null);
    if (!activeData?.groupId || !activeData.tab || !over) return;

    const current = selectSessionPanel(usePanel.getState(), sessionId);
    const overId = String(over.id);
    const targetGroup = groupFromOverId(overId, current);
    if (!targetGroup) return;

    const srcGroup = activeData.groupId;
    const activeKey = activeData.tab.key;

    if (srcGroup === targetGroup) {
      const tabs = current.groups[srcGroup].tabs;
      const fromIdx = tabs.findIndex((item) => item.key === activeKey);
      const toIdx =
        overId === `group:${targetGroup}`
          ? tabs.length - 1
          : tabs.findIndex((item) => item.key === overId);
      if (fromIdx >= 0 && toIdx >= 0 && fromIdx !== toIdx) {
        usePanel.getState().reorderTab(sessionId, srcGroup, fromIdx, toIdx);
      }
      return;
    }

    const dstTabs = current.groups[targetGroup].tabs;
    const dstIndex =
      overId === `group:${targetGroup}`
        ? dstTabs.length
        : dstTabs.findIndex((item) => item.key === overId);
    usePanel
      .getState()
      .moveTabToGroup(sessionId, activeKey, targetGroup, dstIndex >= 0 ? dstIndex : undefined);
  };

  const showExplorer = panel.explorer !== null;
  const explorerCovering = showExplorer && !wide;
  const closeNarrowExplorer = () => {
    if (!wide && panel.explorer !== null) usePanel.getState().setExplorer(sessionId, null);
  };

  return (
    <div
      ref={hostRef}
      className="flex h-full w-full min-w-0 flex-col bg-background text-foreground"
    >
      <DndContext
        sensors={sensors}
        collisionDetection={collisionDetection}
        onDragStart={onDragStart}
        onDragOver={onDragOver}
        onDragEnd={onDragEnd}
        onDragCancel={() => {
          setDragging(null);
          setOverGroup(null);
        }}
      >
        {/* 主顶栏全宽常驻最上方：与左栏、主舞台 h-12 严丝合缝对齐。 */}
        <TabStrip
          sessionId={sessionId}
          groupId="primary"
          isDropTarget={Boolean(
            dragging && dragging.fromGroup !== "primary" && overGroup === "primary",
          )}
          explorerCovering={explorerCovering}
          onSelectTab={closeNarrowExplorer}
        />

        {/* 下方主体：宽面板左树右内容并排；窄面板 Explorer 开启时整洁全宽切换。 */}
        <div className="flex min-h-0 min-w-0 flex-1">
          {explorerCovering ? (
            <div className="moc-fade-in min-h-0 min-w-0 flex-1">
              <ExplorerDrawer sessionId={sessionId} onSelect={closeNarrowExplorer} />
            </div>
          ) : (
            <>
              <AnimatePresence initial={false}>
                {showExplorer && wide && (
                  <m.div
                    key="wide-explorer"
                    initial={{ width: 0, opacity: 0 }}
                    animate={{
                      width: treeWidth,
                      opacity: 1,
                      transition: explorerResizing
                        ? { duration: 0 }
                        : { duration: MOTION_PANEL, ease: EASE_OUT_EXPO },
                    }}
                    exit={{
                      width: 0,
                      opacity: 0,
                      transition: { duration: MOTION_PANEL_EXIT, ease: EASE_STANDARD },
                    }}
                    className="h-full min-w-0 shrink-0 overflow-hidden border-r border-border-subtle"
                  >
                    <div className="h-full" style={{ width: treeWidth }}>
                      <ExplorerDrawer sessionId={sessionId} />
                    </div>
                  </m.div>
                )}
              </AnimatePresence>
              {showExplorer && wide && <ExplorerResizer onResizingChange={setExplorerResizing} />}

              <div className="flex min-h-0 min-w-0 flex-1 flex-col">
                {panel.split === "vertical" ? (
                  <ResizablePanelGroup
                    key={sessionId}
                    orientation="vertical"
                    onLayoutChanged={(layout, meta) => {
                      const primarySize = layout.primary;
                      if (meta.isUserInteraction && typeof primarySize === "number") {
                        usePanel.getState().setSplitRatio(sessionId, primarySize);
                      }
                    }}
                  >
                    <ResizablePanel id="primary" defaultSize={`${panel.splitRatio}%`} minSize="20%">
                      <GroupBody sessionId={sessionId} groupId="primary" />
                    </ResizablePanel>
                    <ResizableHandle />
                    <ResizablePanel
                      id="secondary"
                      defaultSize={`${100 - panel.splitRatio}%`}
                      minSize="20%"
                    >
                      <div className="flex h-full min-h-0 min-w-0 flex-col">
                        <TabStrip
                          sessionId={sessionId}
                          groupId="secondary"
                          isDropTarget={Boolean(
                            dragging &&
                              dragging.fromGroup !== "secondary" &&
                              overGroup === "secondary",
                          )}
                        />
                        <GroupBody sessionId={sessionId} groupId="secondary" />
                      </div>
                    </ResizablePanel>
                  </ResizablePanelGroup>
                ) : (
                  <GroupBody sessionId={sessionId} groupId="primary" />
                )}
              </div>
            </>
          )}
        </div>

        <DragOverlay dropAnimation={null}>
          {dragging ? <TabDragOverlay sessionId={sessionId} tab={dragging.tab} /> : null}
        </DragOverlay>
      </DndContext>
    </div>
  );
}

function GroupBody({ sessionId, groupId }: { sessionId: string; groupId: GroupId }) {
  const panel = usePanel((state) => selectSessionPanel(state, sessionId));
  const group = panel.groups[groupId];
  const activeTab = group.active ? group.tabs.find((item) => item.key === group.active) : undefined;
  const showLauncher = group.launcher || !activeTab;
  const focusGroup = () => {
    const store = usePanel.getState();
    if (selectSessionPanel(store, sessionId).focusedGroup !== groupId) {
      store.focusGroup(sessionId, groupId);
    }
  };

  return (
    <div
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col"
      onFocusCapture={focusGroup}
      onMouseDownCapture={focusGroup}
    >
      <div
        key={showLauncher ? `${sessionId}:${groupId}:launcher` : `${sessionId}:${activeTab.key}`}
        className="moc-fade-in flex h-full min-h-0 min-w-0 flex-1 flex-col"
      >
        {showLauncher ? (
          <LauncherTab
            sessionId={sessionId}
            groupId={groupId}
            autoFocus={group.launcher}
            dismissible={group.launcher && (group.tabs.length > 0 || groupId === "secondary")}
          />
        ) : (
          <ErrorBoundary
            variant="panel"
            scope={`inspector-tab:${activeTab.ref.kind}`}
            resetKeys={[sessionId, activeTab.key]}
            onClose={() => usePanel.getState().closeTab(sessionId, activeTab.key)}
          >
            <TabContent sessionId={sessionId} tab={activeTab} />
          </ErrorBoundary>
        )}
      </div>
    </div>
  );
}
