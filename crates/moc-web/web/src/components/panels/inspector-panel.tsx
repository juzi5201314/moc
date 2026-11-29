// 右侧检查工作台：顶部全宽主标签条（永不被遮挡）+ 下方 Explorer 与多标签内容组。
// 宽面板（≥580px）左树右编辑区并排；窄面板（<580px）Explorer 整洁全宽切换，零黑遮罩与切片碎渣。

import {
  type CollisionDetection,
  closestCenter,
  DndContext,
  type DragEndEvent,
  type DragOverEvent,
  DragOverlay,
  type DragStartEvent,
  PointerSensor,
  pointerWithin,
  TouchSensor,
  useSensor,
  useSensors,
} from "@dnd-kit/core";
import { PlusIcon, SquareTerminalIcon } from "lucide-react";
import { Fragment, useEffect, useRef, useState } from "react";
import { FileCloseConfirm } from "@/components/files/editor-area";
import { ExplorerDrawer, ExplorerResizer } from "@/components/panels/explorer";
import { LauncherTab } from "@/components/panels/launcher-tab";
import { TabContent } from "@/components/panels/registry";
import { TabDragOverlay, TabStrip } from "@/components/panels/tab-strip";
import { Button } from "@/components/ui/button";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "@/components/ui/resizable";
import { useT } from "@/lib/i18n";
import { SHORTCUTS } from "@/lib/shortcuts";
import { useLayout } from "@/store/layout";
import { type GroupId, type PanelTab, selectSessionPanel, usePanel } from "@/store/panel";
import { openNewTerminalTab } from "@/store/panel-actions";

/** 面板宽度达到此值时 Explorer 与内容区并排展示；更窄时在标签条下方整洁全宽切换。 */
const WIDE_EXPLORER_MIN = 580;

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
  const activeSignature = `${panel.focusedGroup}:${focused.active ?? ""}:${focused.launcher ? "1" : "0"}`;
  const prevSig = useRef(activeSignature);
  useEffect(() => {
    if (prevSig.current === activeSignature) return;
    prevSig.current = activeSignature;
    if (!wide && (focused.active || focused.launcher) && panel.explorer !== null) {
      usePanel.getState().setExplorer(sessionId, null);
    }
  }, [activeSignature, wide, panel.explorer, focused.active, focused.launcher, sessionId]);

  // @dnd-kit 拖放状态
  const sensors = useSensors(
    useSensor(PointerSensor, { activationConstraint: { distance: 6 } }),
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
  const hasStageContent =
    panel.groups.primary.tabs.length > 0 ||
    panel.groups.secondary.tabs.length > 0 ||
    panel.groups.primary.launcher ||
    panel.groups.secondary.launcher;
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
        {/* 主顶栏全宽常驻最上方：Explorer 切换 + 主组标签 + 新建/分屏/最大化/收起，永不被遮挡。 */}
        <TabStrip
          sessionId={sessionId}
          groupId="primary"
          isDropTarget={Boolean(
            dragging && dragging.fromGroup !== "primary" && overGroup === "primary",
          )}
          explorerCovering={explorerCovering}
          onSelectTab={closeNarrowExplorer}
        />

        {/* 下方主体：宽屏左树右编辑区并排；窄屏 Explorer 开启时整洁全宽切换，无遮罩无切片。 */}
        <div className="flex min-h-0 min-w-0 flex-1">
          {explorerCovering ? (
            <div className="min-h-0 min-w-0 flex-1">
              <ExplorerDrawer
                sessionId={sessionId}
                onSelect={closeNarrowExplorer}
                onClose={hasStageContent ? closeNarrowExplorer : undefined}
              />
            </div>
          ) : (
            <>
              {showExplorer && wide && (
                <>
                  <div
                    className="h-full min-w-0 shrink-0 overflow-hidden border-r border-border-subtle"
                    style={{ width: treeWidth }}
                  >
                    <ExplorerDrawer sessionId={sessionId} />
                  </div>
                  <ExplorerResizer />
                </>
              )}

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

      <FileCloseConfirm sessionId={sessionId} />
    </div>
  );
}

function GroupBody({ sessionId, groupId }: { sessionId: string; groupId: GroupId }) {
  const panel = usePanel((state) => selectSessionPanel(state, sessionId));
  const group = panel.groups[groupId];
  const activeTab = group.active ? group.tabs.find((item) => item.key === group.active) : undefined;

  return (
    <div
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col"
      onMouseDownCapture={() => {
        if (panel.focusedGroup !== groupId) usePanel.getState().focusGroup(sessionId, groupId);
      }}
    >
      {group.launcher ? (
        <LauncherTab
          key={`${sessionId}:${groupId}:launcher`}
          sessionId={sessionId}
          groupId={groupId}
        />
      ) : activeTab ? (
        <TabContent sessionId={sessionId} tab={activeTab} />
      ) : (
        <EmptyGroupStage sessionId={sessionId} groupId={groupId} />
      )}
    </div>
  );
}

const HINT_KEYS = new Set(["keys.quick_open", "keys.terminal", "keys.inspector", "keys.palette"]);

/** 空工作区：安静的快捷键指引与常用入口按钮，不放装饰插画。 */
function EmptyGroupStage({ sessionId, groupId }: { sessionId: string; groupId: GroupId }) {
  const t = useT();
  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-center gap-6 px-6">
      <dl className="grid w-56 grid-cols-[1fr_auto] gap-x-6 gap-y-2.5 text-xs">
        {SHORTCUTS.filter((item) => HINT_KEYS.has(item.label)).map((item) => (
          <Fragment key={item.label}>
            <dt className="text-text-tertiary">{t(item.label)}</dt>
            <dd className="text-right text-text-tertiary tabular-nums">{item.keys}</dd>
          </Fragment>
        ))}
      </dl>
      <div className="flex items-center gap-2">
        <Button
          size="xs"
          variant="ghost"
          onClick={() => usePanel.getState().openLauncher(sessionId, groupId)}
        >
          <PlusIcon data-icon="inline-start" />
          {t("nt.open")}
        </Button>
        <Button
          size="xs"
          variant="ghost"
          onClick={() => void openNewTerminalTab(sessionId, undefined, { group: groupId })}
        >
          <SquareTerminalIcon data-icon="inline-start" />
          {t("insp.terminal")}
        </Button>
      </div>
    </div>
  );
}
