import { Loader2Icon } from "lucide-react";
import { MotionConfig } from "motion/react";
import { lazy, Suspense, useEffect } from "react";
import { ChatThread } from "@/components/chat/chat-thread";
import { ComposerBar } from "@/components/chat/composer-bar";
import { SessionHeader, SubagentFocusHeader } from "@/components/chat/session-header";
import { WelcomeView } from "@/components/chat/welcome";
import { useDelayedFlag } from "@/components/common/motion";
import { ContextDialog } from "@/components/context/context-dialog";
import { CommandPalette } from "@/components/dialogs/command-palette";
import { DeleteSessionDialog } from "@/components/dialogs/delete-session-dialog";
import { DeleteWorkspaceDialog } from "@/components/dialogs/delete-workspace-dialog";
import { DoctorDialog } from "@/components/dialogs/doctor-dialog";
import { FeaturesDialog } from "@/components/dialogs/features-dialog";
import { MonitorDialog } from "@/components/dialogs/monitor-dialog";
import { ToolsDialog } from "@/components/dialogs/tools-dialog";
import { WorkspacePicker } from "@/components/dialogs/workspace-picker";
import { AppFrame } from "@/components/layout/AppFrame";
import { InspectorPanel } from "@/components/panels/inspector-panel";
import { QuickOpenDialog } from "@/components/panels/quick-open-dialog";
import { SubagentComposer } from "@/components/panels/subagent-composer";
import { PluginsPage } from "@/components/settings/plugins-page";
import { SettingsDialog } from "@/components/settings/settings-dialog";
import { WorkspaceSidebar } from "@/components/sidebar/workspace-sidebar";
import { SketchModalHost } from "@/components/sketch/sketch-host";
import { Toaster } from "@/components/ui/sonner";
import { TooltipProvider } from "@/components/ui/tooltip";
import { WorkflowApprovalDialog } from "@/components/workflow/workflow-approval-dialog";
import { useRoute } from "@/lib/route";
import { useDocumentStatusSync } from "@/lib/session-alerts";
import { useGlobalShortcuts } from "@/lib/shortcuts";
import { useThemeSync } from "@/lib/theme";
import { rpc } from "@/protocol/client";
import { createQuickSession, loadReadOnlySession } from "@/store/lifecycle";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { useSessionMeta } from "@/store/session-meta";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { popSubagentFocus, useUi } from "@/store/ui";
import { selectSessionWorkflow, setWorkflowApprovalOpen, useWorkflow } from "@/store/workflow";
import "@/store/browser";
import "@/store/connection";
import "@/store/dispatch";

const ImagePlaygroundApp = lazy(() => import("@/components/image-playground/playground-app"));
const ReportsPage = lazy(() => import("@/components/reports/reports-page"));

const EMPTY_FOCUS_STACK: readonly string[] = [];

export function App() {
  useThemeSync();
  useGlobalShortcuts();
  useDocumentStatusSync();
  // files store 只读 cwd，避免 store 间循环依赖。

  const route = useRoute();
  const inPlayground = route === "image";
  const needsDraft = route === "agent" || route === "plugins";

  const toolsSession = useUi((state) => state.toolsSession);
  const active = useTabs((state) => state.active);
  const sessionId = active ?? "draft-session";
  const wfApproval = useWorkflow((s) => selectSessionWorkflow(s, sessionId).approvals[0] ?? null);
  const wfApprovalCount = useWorkflow((s) => selectSessionWorkflow(s, sessionId).approvals.length);
  const wfApprovalOpen = useWorkflow((s) => selectSessionWorkflow(s, sessionId).approvalOpen);
  const focusedStack = useUi((state) => state.focusedAgents[sessionId]) ?? EMPTY_FOCUS_STACK;
  const focusedAgentId = focusedStack.at(-1) ?? null;
  const focusedParentId =
    focusedStack.length > 1 ? focusedStack[focusedStack.length - 2] : sessionId;
  const focusedReady = useTranscript((state) =>
    focusedAgentId ? Boolean(state.bySession[focusedAgentId]) : false,
  );
  const panelOpen = usePanel((state) => selectSessionPanel(state, sessionId).open);
  const panelMaximized = usePanel((state) => selectSessionPanel(state, sessionId).maximized);
  // 草稿与还没有任何消息的会话走欢迎页；真实会话还在加载时显示占位。
  const stage = useTranscript((state) => {
    const view = state.bySession[sessionId];
    if (!view) return sessionId === "draft-session" ? "welcome" : "loading";
    return view.blocks.length === 0 && !view.running && !view.hasMore ? "welcome" : "chat";
  });
  const showStageSpinner = useDelayedFlag(stage === "loading", 150);
  const showFocusedSpinner = useDelayedFlag(Boolean(focusedAgentId && !focusedReady), 150);

  useEffect(() => {
    rpc.connect();
    return () => rpc.dispose();
  }, []);

  useEffect(() => {
    if (!active && needsDraft) createQuickSession();
  }, [active, needsDraft]);

  useEffect(() => {
    if (route === "agent" && active && active !== "draft-session") {
      useSessionMeta.getState().markRead(active);
    }
  }, [route, active]);

  useEffect(() => {
    if (focusedAgentId) {
      void loadReadOnlySession(focusedAgentId).catch(() => undefined);
    }
  }, [focusedAgentId]);

  // Full View 聚焦子代理时，非编辑态按 Esc 退出一层回到父会话（与 TUI 键位对齐）。
  useEffect(() => {
    if (!focusedAgentId || (panelOpen && panelMaximized)) return;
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
  }, [focusedAgentId, panelOpen, panelMaximized, sessionId]);

  return (
    <MotionConfig reducedMotion="user">
      <TooltipProvider delayDuration={300}>
        {inPlayground ? (
          <Suspense
            fallback={
              <div className="flex h-dvh w-screen items-center justify-center bg-background">
                <Loader2Icon className="size-5 animate-spin text-text-tertiary" />
              </div>
            }
          >
            <ImagePlaygroundApp />
          </Suspense>
        ) : route === "plugins" ? (
          <AppFrame
            main={
              <div className="moc-fade-in flex h-full min-h-0 flex-1 flex-col">
                <PluginsPage />
              </div>
            }
            rightbar={null}
          />
        ) : route === "reports" ? (
          <AppFrame
            main={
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
                    className="moc-fade-in flex h-full min-h-0 flex-1 flex-col"
                  >
                    <SubagentFocusHeader rootSessionId={sessionId} stack={focusedStack} />
                    {focusedReady ? (
                      <ChatThread sessionId={focusedAgentId} />
                    ) : (
                      <div className="flex flex-1 items-center justify-center">
                        {showFocusedSpinner && (
                          <Loader2Icon className="moc-fade-in size-5 animate-spin text-text-tertiary" />
                        )}
                      </div>
                    )}
                    <SubagentComposer
                      parentSessionId={focusedParentId}
                      agentId={focusedAgentId}
                      variant="full"
                      onEscapeEmpty={() => popSubagentFocus(sessionId)}
                    />
                  </div>
                ) : stage === "welcome" ? (
                  <div className="moc-fade-in flex h-full min-h-0 flex-1 flex-col">
                    <WelcomeView sessionId={sessionId} />
                  </div>
                ) : stage === "loading" ? (
                  <div className="flex h-full flex-1 items-center justify-center">
                    {showStageSpinner && (
                      <Loader2Icon className="moc-fade-in size-5 animate-spin text-text-tertiary" />
                    )}
                  </div>
                ) : (
                  <div className="moc-fade-in flex h-full min-h-0 flex-1 flex-col">
                    <SessionHeader sessionId={sessionId} />
                    <ChatThread sessionId={sessionId} />
                    <ComposerBar sessionId={sessionId} />
                  </div>
                )
              }
              rightbar={<InspectorPanel sessionId={sessionId} />}
              rightbarOpen={panelOpen}
              rightbarMaximized={panelMaximized}
              onCloseRightbar={() => usePanel.getState().setOpen(sessionId, false)}
              onRestoreRightbar={() => usePanel.getState().setMaximized(sessionId, false)}
            />
            <WorkflowApprovalDialog
              sessionId={sessionId}
              approval={wfApproval}
              queueCount={wfApprovalCount}
              open={wfApprovalOpen && wfApproval !== null}
              onOpenChange={(open) => setWorkflowApprovalOpen(sessionId, open)}
            />
            <WorkspacePicker />
            <CommandPalette />
            <QuickOpenDialog sessionId={sessionId} />
            <DeleteSessionDialog />
            <DeleteWorkspaceDialog />
            <ToolsDialog
              sessionId={toolsSession}
              onClose={() => useUi.getState().set({ toolsSession: null })}
            />
            <FeaturesDialog />
            <DoctorDialog />
            <MonitorDialog />
            <ContextDialog />
          </>
        )}
        <SettingsDialog />
        <SketchModalHost />
        <Toaster />
      </TooltipProvider>
    </MotionConfig>
  );
}
