import { Loader2Icon } from "lucide-react";
import { domAnimation, LazyMotion, MotionConfig } from "motion/react";
import { type ReactNode, Suspense, useEffect, useState } from "react";
import { BrowserWaitingBar } from "@/components/chat/browser-waiting-bar";
import { ChatThread } from "@/components/chat/chat-thread";
import { ComposerBar } from "@/components/chat/composer-bar";
import { SessionHeader, SubagentFocusHeader } from "@/components/chat/session-header";
import { WelcomeView } from "@/components/chat/welcome";
import { WorktreeBanner } from "@/components/chat/worktree-banner";
import { ErrorBoundary, lazyRetry } from "@/components/common/error-boundary";
import { ChatOutlineProvider } from "@/components/common/markdown-outline";
import { useDelayedFlag } from "@/components/common/motion";
import { DeleteSessionDialog } from "@/components/dialogs/delete-session-dialog";
import { DeleteWorkspaceDialog } from "@/components/dialogs/delete-workspace-dialog";
import { ShellCheckDialog } from "@/components/dialogs/shell-check-dialog";
import { FileCloseConfirm } from "@/components/files/file-close-confirm";
import { AppFrame } from "@/components/layout/AppFrame";
import { SubagentComposer } from "@/components/panels/subagent-composer";
import { RemoteNotice } from "@/components/remote-notice";
import { settingsDialog } from "@/components/settings/settings-entry";
import { SettingsContent, SettingsFrame } from "@/components/settings/settings-loading";
import { WorkspaceSidebar } from "@/components/sidebar/workspace-sidebar";
import { SketchModalHost } from "@/components/sketch/sketch-host";
import { Toaster } from "@/components/ui/sonner";
import { TooltipProvider } from "@/components/ui/tooltip";
import { WorktreeNotice } from "@/components/worktrees/worktree-notice";
import { useRoute } from "@/lib/route";
import { useSessionAlertSync } from "@/lib/session-alerts";
import { useGlobalShortcuts } from "@/lib/shortcuts";
import { useThemeSync } from "@/lib/theme";
import { useWindowActivitySync } from "@/lib/window-activity";
import { rpc } from "@/protocol/client";
import { useConnection } from "@/store/connection";
import { createQuickSession, loadReadOnlySession } from "@/store/lifecycle";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { connectRemote, useRemote } from "@/store/remote";
import { refreshSessionsOnResume } from "@/store/sessions";
import { useSubscriptions } from "@/store/subscriptions";
import { useTabs } from "@/store/tabs";
import { getThreadScroll } from "@/store/thread-scroll";
import { useTranscript } from "@/store/transcript";
import { popSubagentFocus, useUi } from "@/store/ui";
import { connectUpdates, useUpdates } from "@/store/updates";
import "@/store/browser";
import "@/store/composer-persist";
import "@/store/connection";
import "@/store/dispatch";

const InspectorPanel = lazyRetry(() =>
  import("@/components/panels/inspector-panel").then((m) => ({ default: m.InspectorPanel })),
);
const ImagePlaygroundApp = lazyRetry(() => import("@/components/image-playground/playground-app"));
const ReportsPage = lazyRetry(() => import("@/components/reports/reports-page"));
const PluginsPage = lazyRetry(() =>
  import("@/components/settings/plugins-page").then((m) => ({ default: m.PluginsPage })),
);
const ContextDialog = lazyRetry(() =>
  import("@/components/context/context-dialog").then((m) => ({ default: m.ContextDialog })),
);
const CommandPalette = lazyRetry(() =>
  import("@/components/dialogs/command-palette").then((m) => ({ default: m.CommandPalette })),
);
const QuickOpenDialog = lazyRetry(() =>
  import("@/components/panels/quick-open-dialog").then((m) => ({ default: m.QuickOpenDialog })),
);
const WorkspacePicker = lazyRetry(() =>
  import("@/components/dialogs/workspace-picker").then((m) => ({ default: m.WorkspacePicker })),
);
const ToolsDialog = lazyRetry(() =>
  import("@/components/dialogs/tools-dialog").then((m) => ({ default: m.ToolsDialog })),
);
const FeaturesDialog = lazyRetry(() =>
  import("@/components/dialogs/features-dialog").then((m) => ({ default: m.FeaturesDialog })),
);
const DoctorDialog = lazyRetry(() =>
  import("@/components/dialogs/doctor-dialog").then((m) => ({ default: m.DoctorDialog })),
);
const UpdateDialog = lazyRetry(() => import("@/components/dialogs/update-dialog"));
const RemoteDialog = lazyRetry(() => import("@/components/dialogs/remote-dialog"));
const MonitorDialog = lazyRetry(() =>
  import("@/components/dialogs/monitor-dialog").then((m) => ({ default: m.MonitorDialog })),
);
const WorktreesDialog = lazyRetry(() =>
  import("@/components/worktrees/worktrees-dialog").then((m) => ({ default: m.WorktreesDialog })),
);

const EMPTY_FOCUS_STACK: readonly string[] = [];

/** 延后卸载开关：未激活前不挂载（避免拉取分包）；关闭后延迟 250ms 卸载以保留退场动效与关闭副作用。 */
function useKeepMounted(active: boolean, delayMs = 250): boolean {
  const [keepMounted, setKeepMounted] = useState(active);

  useEffect(() => {
    if (active) {
      setKeepMounted(true);
      return;
    }
    if (!keepMounted) return;
    const timer = window.setTimeout(() => setKeepMounted(false), delayMs);
    return () => window.clearTimeout(timer);
  }, [active, keepMounted, delayMs]);

  return active || keepMounted;
}

/** 懒加载模态框宿主：未打开前不拉取分包；关闭后延迟 250ms 卸载以保留退场动效与关闭副作用。 */
function LazyModal({
  active,
  onClose,
  scope,
  children,
}: {
  active: boolean;
  onClose?: () => void;
  scope?: string;
  children: ReactNode;
}) {
  const mounted = useKeepMounted(active);
  if (!mounted) return null;
  return (
    <ErrorBoundary variant="modal" active={active} onClose={onClose} scope={scope}>
      <Suspense fallback={null}>{children}</Suspense>
    </ErrorBoundary>
  );
}

/** 检查面板分包加载占位：150ms 内不闪旋转图标，避免本地命中缓存时出现抖动。 */
function InspectorLoadingFallback() {
  const showSpinner = useDelayedFlag(true, 150);
  return (
    <div className="flex h-full w-full flex-1 items-center justify-center bg-background">
      {showSpinner && (
        <Loader2Icon className="moc-fade-in size-5 animate-spin text-text-tertiary" />
      )}
    </div>
  );
}

/** 独立挂载全局会话提醒同步，避免状态汇总变更触发根 App 全树重渲染。 */
function SessionAlertSyncHost() {
  useSessionAlertSync();
  return null;
}

export function App() {
  useThemeSync();
  useWindowActivitySync();
  useGlobalShortcuts();
  // files store 只读 cwd，避免 store 间循环依赖。

  const route = useRoute();
  const inPlayground = route === "image";
  const needsDraft = route === "agent" || route === "plugins";

  const toolsSession = useUi((state) => state.toolsSession);
  const folderPickerOpen = useUi((state) => state.folderPicker.open);
  const paletteOpen = useUi((state) => state.palette);
  const quickOpen = useUi((state) => state.quickOpen);
  const featuresOpen = useUi((state) => state.features);
  const doctorOpen = useUi((state) => state.doctor);
  const updateOpen = useUpdates((state) => state.open);
  const remoteOpen = useRemote((state) => state.open);
  const monitorOpen = useUi((state) => state.monitor);
  const worktreesOpen = useUi((state) => state.worktrees.open);
  const contextDialogOpen = useUi((state) => state.contextDialog !== null);
  const settingsOpen = useUi((state) => state.settings.open);
  const active = useTabs((state) => state.active);
  const sessionId = active ?? "draft-session";
  const online = useConnection((state) => state.status === "online");
  const targetSyncing = useSubscriptions((state) => Boolean(state.syncing[sessionId]));
  const targetHasView = useTranscript((state) => Boolean(state.bySession[sessionId]));
  const targetWaitForSync =
    sessionId !== "draft-session" &&
    targetSyncing &&
    online &&
    (getThreadScroll(sessionId, false)?.atBottom ?? true);
  const targetReady = sessionId === "draft-session" || (targetHasView && !targetWaitForSync);

  // 切入尚未就绪的新会话或贴底同步中的会话时，150ms 内保持展示上一个已就绪会话：
  // 消除本地快速切换时的整屏白屏与顶栏/输入框卸载重挂，超 150ms 再切到加载指示器。
  const [settledSessionId, setSettledSessionId] = useState<string | null>(() =>
    targetReady ? sessionId : null,
  );
  if (targetReady && settledSessionId !== sessionId) {
    setSettledSessionId(sessionId);
  }
  const previousHasView = useTranscript((state) =>
    settledSessionId && settledSessionId !== "draft-session"
      ? Boolean(state.bySession[settledSessionId])
      : false,
  );
  const loadingTimedOut = useDelayedFlag(!targetReady, 150);
  const holdingPrevious =
    !targetReady &&
    !loadingTimedOut &&
    settledSessionId !== null &&
    settledSessionId !== sessionId &&
    settledSessionId !== "draft-session" &&
    previousHasView;
  const stageSessionId = holdingPrevious ? settledSessionId : sessionId;

  const targetFocusedStack = useUi((state) => state.focusedAgents[sessionId]) ?? EMPTY_FOCUS_STACK;
  const targetFocusedAgentId = targetFocusedStack.at(-1) ?? null;
  const focusedStack = useUi((state) => state.focusedAgents[stageSessionId]) ?? EMPTY_FOCUS_STACK;
  const focusedAgentId = focusedStack.at(-1) ?? null;
  const focusedParentId =
    focusedStack.length > 1 ? focusedStack[focusedStack.length - 2] : stageSessionId;
  const focusedReady = useTranscript((state) =>
    focusedAgentId ? Boolean(state.metaBySession[focusedAgentId]) : false,
  );
  const panelOpen = usePanel((state) => selectSessionPanel(state, sessionId).open);
  const panelMaximized = usePanel((state) => selectSessionPanel(state, sessionId).maximized);
  const inspectorMounted = useKeepMounted(panelOpen);
  // 草稿与还没有任何消息的会话走欢迎页；真实会话还在加载时显示占位。
  const stage = useTranscript((state) => {
    const view = state.bySession[stageSessionId];
    if (!view) return stageSessionId === "draft-session" ? "welcome" : "loading";
    // 首条消息尚未入库时也要让用户能处理准备失败或恢复历史。
    const status = view.info.worktree?.status;
    if (status === "prepare_failed" || status === "preparing" || status === "cleaned")
      return "chat";
    return view.blocks.length === 0 && !view.running && !view.hasMore ? "welcome" : "chat";
  });
  const showStageSpinner = stage === "loading" && loadingTimedOut;
  const showFocusedSpinner = useDelayedFlag(Boolean(focusedAgentId && !focusedReady), 150);

  useEffect(() => {
    rpc.connect(refreshSessionsOnResume);
    return () => rpc.dispose();
  }, []);

  useEffect(connectUpdates, []);
  useEffect(connectRemote, []);

  useEffect(() => {
    if (!active && needsDraft) createQuickSession(undefined, "init");
  }, [active, needsDraft]);

  useEffect(() => {
    if (targetFocusedAgentId) {
      void loadReadOnlySession(targetFocusedAgentId).catch(() => undefined);
    }
  }, [targetFocusedAgentId]);

  // Full View 聚焦子代理时，非编辑态按 Esc 退出一层回到父会话（与 TUI 键位对齐）。
  useEffect(() => {
    if (holdingPrevious || !focusedAgentId || (panelOpen && panelMaximized)) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      if (useUi.getState().overviewOpen) return;
      if (
        document.querySelector(
          '[data-state="open"]:is([role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"])',
        )
      ) {
        return;
      }
      const el = document.activeElement;
      if (
        el instanceof HTMLElement &&
        (el.isContentEditable ||
          el.tagName === "INPUT" ||
          el.tagName === "TEXTAREA" ||
          el.tagName === "SELECT" ||
          el.closest(".cm-editor, .xterm"))
      ) {
        return;
      }
      event.preventDefault();
      popSubagentFocus(sessionId);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [holdingPrevious, focusedAgentId, panelOpen, panelMaximized, sessionId]);

  return (
    <MotionConfig reducedMotion="user">
      <LazyMotion features={domAnimation}>
        <TooltipProvider delayDuration={300}>
          {inPlayground ? (
            <ErrorBoundary variant="page" scope="route:image" resetKeys={[route]}>
              <Suspense
                fallback={
                  <div className="flex h-dvh w-screen items-center justify-center bg-background">
                    <Loader2Icon className="size-5 animate-spin text-text-tertiary" />
                  </div>
                }
              >
                <ImagePlaygroundApp />
              </Suspense>
            </ErrorBoundary>
          ) : route === "plugins" ? (
            <AppFrame
              main={
                <ErrorBoundary variant="panel" scope="route:plugins" resetKeys={[route]}>
                  <Suspense
                    fallback={
                      <div className="flex flex-1 items-center justify-center">
                        <Loader2Icon className="size-5 animate-spin text-text-tertiary" />
                      </div>
                    }
                  >
                    <div className="moc-fade-in flex h-full min-h-0 flex-1 flex-col">
                      <PluginsPage />
                    </div>
                  </Suspense>
                </ErrorBoundary>
              }
              rightbar={null}
            />
          ) : route === "reports" ? (
            <AppFrame
              main={
                <ErrorBoundary variant="panel" scope="route:reports" resetKeys={[route]}>
                  <Suspense
                    fallback={
                      <div className="flex flex-1 items-center justify-center">
                        <Loader2Icon className="size-5 animate-spin text-text-tertiary" />
                      </div>
                    }
                  >
                    <div className="moc-fade-in flex h-full min-h-0 flex-1 flex-col">
                      <ReportsPage />
                    </div>
                  </Suspense>
                </ErrorBoundary>
              }
              rightbar={null}
            />
          ) : (
            <>
              <AppFrame
                sidebar={<WorkspaceSidebar />}
                location={sessionId}
                main={
                  focusedAgentId ? (
                    <div
                      key={`agent:${focusedAgentId}`}
                      aria-busy={holdingPrevious || undefined}
                      className={
                        holdingPrevious
                          ? "moc-fade-in pointer-events-none flex h-full min-h-0 flex-1 flex-col"
                          : "moc-fade-in flex h-full min-h-0 flex-1 flex-col"
                      }
                    >
                      <ChatOutlineProvider>
                        <SubagentFocusHeader rootSessionId={stageSessionId} stack={focusedStack} />
                        {focusedReady ? (
                          <ErrorBoundary
                            variant="panel"
                            scope="panel:subagent-chat"
                            resetKeys={[sessionId, focusedAgentId]}
                          >
                            <ChatThread sessionId={focusedAgentId} />
                          </ErrorBoundary>
                        ) : (
                          <div className="flex flex-1 items-center justify-center">
                            {showFocusedSpinner && (
                              <Loader2Icon className="moc-fade-in size-5 animate-spin text-text-tertiary" />
                            )}
                          </div>
                        )}
                      </ChatOutlineProvider>
                      <SubagentComposer
                        parentSessionId={focusedParentId}
                        agentId={focusedAgentId}
                        variant="full"
                        onEscapeEmpty={() => popSubagentFocus(stageSessionId)}
                      />
                    </div>
                  ) : stage === "welcome" ? (
                    <div className="moc-fade-in flex h-full min-h-0 flex-1 flex-col">
                      <WorktreeNotice sessionId={stageSessionId} />
                      <WelcomeView sessionId={stageSessionId} />
                    </div>
                  ) : stage === "loading" ? (
                    <div className="flex h-full flex-1 items-center justify-center">
                      {showStageSpinner && (
                        <Loader2Icon className="moc-fade-in size-5 animate-spin text-text-tertiary" />
                      )}
                    </div>
                  ) : (
                    <div
                      aria-busy={holdingPrevious || undefined}
                      className={
                        holdingPrevious
                          ? "moc-fade-in pointer-events-none flex h-full min-h-0 flex-1 flex-col"
                          : "moc-fade-in flex h-full min-h-0 flex-1 flex-col"
                      }
                    >
                      <ChatOutlineProvider>
                        <SessionHeader sessionId={stageSessionId} />
                        <div className="shrink-0 px-4 empty:hidden">
                          <WorktreeBanner sessionId={stageSessionId} />
                          <WorktreeNotice sessionId={stageSessionId} />
                        </div>
                        <ErrorBoundary
                          variant="panel"
                          scope="panel:chat"
                          resetKeys={[stageSessionId]}
                        >
                          <ChatThread sessionId={stageSessionId} />
                        </ErrorBoundary>
                      </ChatOutlineProvider>
                      <BrowserWaitingBar sessionId={stageSessionId} />
                      <ComposerBar sessionId={stageSessionId} />
                    </div>
                  )
                }
                rightbar={
                  inspectorMounted ? (
                    <ErrorBoundary
                      variant="panel"
                      scope="panel:inspector"
                      resetKeys={[sessionId]}
                      onClose={() => usePanel.getState().setOpen(sessionId, false)}
                    >
                      <Suspense fallback={<InspectorLoadingFallback />}>
                        <InspectorPanel sessionId={sessionId} />
                      </Suspense>
                    </ErrorBoundary>
                  ) : null
                }
                rightbarOpen={panelOpen}
                rightbarMaximized={panelMaximized}
                onCloseRightbar={() => usePanel.getState().setOpen(sessionId, false)}
                onRestoreRightbar={() => usePanel.getState().setMaximized(sessionId, false)}
              />
              <LazyModal
                active={folderPickerOpen}
                scope="modal:workspace-picker"
                onClose={() => useUi.getState().set({ folderPicker: { open: false } })}
              >
                <WorkspacePicker />
              </LazyModal>
              <LazyModal
                active={paletteOpen}
                scope="modal:command-palette"
                onClose={() => useUi.getState().set({ palette: false })}
              >
                <CommandPalette />
              </LazyModal>
              <LazyModal
                active={quickOpen}
                scope="modal:quick-open"
                onClose={() => useUi.getState().set({ quickOpen: false })}
              >
                <QuickOpenDialog sessionId={sessionId} />
              </LazyModal>
              <FileCloseConfirm sessionId={sessionId} />
              <DeleteSessionDialog />
              <DeleteWorkspaceDialog />
              <LazyModal
                active={toolsSession !== null}
                scope="modal:tools"
                onClose={() => useUi.getState().set({ toolsSession: null })}
              >
                <ToolsDialog
                  sessionId={toolsSession}
                  onClose={() => useUi.getState().set({ toolsSession: null })}
                />
              </LazyModal>
              <LazyModal
                active={featuresOpen}
                scope="modal:features"
                onClose={() => useUi.getState().set({ features: false })}
              >
                <FeaturesDialog />
              </LazyModal>
              <ShellCheckDialog />
              <LazyModal
                active={doctorOpen}
                scope="modal:doctor"
                onClose={() => useUi.getState().set({ doctor: false })}
              >
                <DoctorDialog />
              </LazyModal>
              <LazyModal
                active={monitorOpen}
                scope="modal:monitor"
                onClose={() => useUi.getState().set({ monitor: false })}
              >
                <MonitorDialog />
              </LazyModal>
              <LazyModal
                active={worktreesOpen}
                scope="modal:worktrees"
                onClose={() => useUi.getState().set({ worktrees: { open: false } })}
              >
                <WorktreesDialog />
              </LazyModal>
              <LazyModal
                active={contextDialogOpen}
                scope="modal:context"
                onClose={() => useUi.getState().set({ contextDialog: null })}
              >
                <ContextDialog />
              </LazyModal>
            </>
          )}
          <LazyModal
            active={settingsOpen}
            scope="modal:settings"
            onClose={() => useUi.getState().set({ settings: { open: false } })}
          >
            <SettingsFrame>
              <SettingsContent source={settingsDialog} dialog>
                {(Settings) => <Settings />}
              </SettingsContent>
            </SettingsFrame>
          </LazyModal>
          <LazyModal
            active={updateOpen}
            scope="modal:update"
            onClose={() => useUpdates.getState().setOpen(false)}
          >
            <UpdateDialog />
          </LazyModal>
          <LazyModal
            active={remoteOpen}
            scope="modal:remote"
            onClose={() => useRemote.getState().setOpen(false)}
          >
            <RemoteDialog />
          </LazyModal>
          <SessionAlertSyncHost />
          <SketchModalHost />
          <Toaster />
          <RemoteNotice />
        </TooltipProvider>
      </LazyMotion>
    </MotionConfig>
  );
}
