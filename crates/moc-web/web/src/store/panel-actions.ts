// 面板标签的跨 store 协调动作：关闭前脏文件检查、终端 PTY 生命周期联动、
// Workflow / Subagent 标签打开与 Ctrl+` 快捷键调度。
// 独立成模块以保持 panel.ts 对业务 store 的零依赖。

import { toast } from "sonner";
import { t } from "@/lib/i18n";
import { sortSubagents } from "@/lib/subagents";
import { askCloseDirtyFile, disposeFileBuffer, isFileDirty, targetKey } from "./files";
import { loadReadOnlySession } from "./lifecycle";
import {
  type GroupId,
  getActiveTab,
  hasTabMatching,
  selectSessionPanel,
  type TabRef,
  usePanel,
} from "./panel";
import { useSessions } from "./sessions";
import { closeTerminal, refreshTerminals, spawnTerminal, useTerminals } from "./terminal";
import { useTranscript } from "./transcript";
import { clearSubagentFocus, pushSubagentFocus, replaceSubagentFocusTop, useUi } from "./ui";
import { openWorkflowRun, setWorkflowRunList, workflowRuns } from "./workflow";

function sessionCwd(sessionId: string): string | undefined {
  if (sessionId === "draft-session") return useSessions.getState().draftSession?.cwd;
  return useTranscript.getState().bySession[sessionId]?.info.cwd;
}

function findTabRef(sessionId: string, key: string): TabRef | null {
  const panel = selectSessionPanel(usePanel.getState(), sessionId);
  for (const groupId of ["primary", "secondary"] as const) {
    const hit = panel.groups[groupId].tabs.find((item) => item.key === key);
    if (hit) return hit.ref;
  }
  return null;
}

/** 释放被关闭标签关联的外部资源（文件缓冲或无其他会话引用的 PTY）。 */
function releaseClosedRef(sessionId: string, ref: TabRef): void {
  if (ref.kind === "file") {
    disposeFileBuffer(sessionId, targetKey(ref.target));
    return;
  }
  if (ref.kind === "terminal") {
    const stillReferenced = hasTabMatching(
      (other) => other.kind === "terminal" && other.ptyId === ref.ptyId,
      sessionId,
    );
    if (!stillReferenced) {
      const cwd = sessionCwd(sessionId);
      if (cwd) void closeTerminal(cwd, ref.ptyId);
    }
  }
}

/**
 * 关闭单个面板标签：未保存文件先弹确认框（除非 force），
 * 终端标签在无其他会话引用时同步终止对应 PTY。
 */
export function requestClosePanelTab(
  sessionId: string,
  key: string,
  options: { force?: boolean } = {},
): boolean {
  const ref = findTabRef(sessionId, key);
  if (!ref) return false;
  if (ref.kind === "file" && !options.force) {
    const fileKey = targetKey(ref.target);
    if (isFileDirty(sessionId, fileKey)) {
      usePanel.getState().activateTab(sessionId, key);
      askCloseDirtyFile(sessionId, fileKey);
      return false;
    }
  }
  const closed = usePanel.getState().closeTab(sessionId, key);
  if (closed) releaseClosedRef(sessionId, closed);
  return closed !== null;
}

/** 批量关闭标签（右键菜单：关闭其他 / 关闭右侧 / 关闭全部）；遇到未保存文件时跳过并提示首项确认。 */
function closeManyTabs(sessionId: string, keys: string[]): void {
  let firstDirty: { tabKey: string; fileKey: string } | null = null;
  for (const key of keys) {
    const ref = findTabRef(sessionId, key);
    if (!ref) continue;
    if (ref.kind === "file") {
      const fileKey = targetKey(ref.target);
      if (isFileDirty(sessionId, fileKey)) {
        if (!firstDirty) firstDirty = { tabKey: key, fileKey };
        continue;
      }
    }
    const closed = usePanel.getState().closeTab(sessionId, key);
    if (closed) releaseClosedRef(sessionId, closed);
  }
  if (firstDirty) {
    usePanel.getState().activateTab(sessionId, firstDirty.tabKey);
    askCloseDirtyFile(sessionId, firstDirty.fileKey);
  }
}

export function requestCloseOtherTabs(sessionId: string, groupId: GroupId, keepKey: string): void {
  const group = selectSessionPanel(usePanel.getState(), sessionId).groups[groupId];
  const keys = group.tabs
    .filter((item) => item.key !== keepKey && !item.pinned)
    .map((item) => item.key);
  closeManyTabs(sessionId, keys);
}

export function requestCloseTabsToRight(
  sessionId: string,
  groupId: GroupId,
  fromKey: string,
): void {
  const group = selectSessionPanel(usePanel.getState(), sessionId).groups[groupId];
  const idx = group.tabs.findIndex((item) => item.key === fromKey);
  if (idx < 0) return;
  const keys = group.tabs
    .slice(idx + 1)
    .filter((item) => !item.pinned)
    .map((item) => item.key);
  closeManyTabs(sessionId, keys);
}

export function requestCloseAllTabs(sessionId: string, groupId: GroupId): void {
  const group = selectSessionPanel(usePanel.getState(), sessionId).groups[groupId];
  const unpinned = group.tabs.filter((item) => !item.pinned);
  const targets = unpinned.length > 0 ? unpinned : group.tabs;
  closeManyTabs(
    sessionId,
    targets.map((item) => item.key),
  );
}

/** 强制终止某终端 PTY 并关闭当前会话里的对应标签。 */
export function terminateTerminalTab(sessionId: string, ptyId: number): void {
  usePanel.getState().closeTab(sessionId, `terminal:${ptyId}`);
  const cwd = sessionCwd(sessionId);
  if (cwd) void closeTerminal(cwd, ptyId);
}

/** 在指定 cwd 新建 PTY 并在当前会话打开终端标签。 */
export async function openNewTerminalTab(
  sessionId: string,
  cwdOverride?: string,
  options: { group?: GroupId; replaceKey?: string } = {},
): Promise<void> {
  const cwd = cwdOverride ?? sessionCwd(sessionId);
  if (!cwd) {
    toast.error(t("term.no_cwd"));
    return;
  }
  const item = await spawnTerminal(cwd);
  if (!item) return;
  const ref: TabRef = { kind: "terminal", ptyId: item.id };
  if (options.replaceKey) {
    usePanel.getState().replaceTabRef(sessionId, options.replaceKey, ref);
  } else {
    usePanel.getState().openTab(sessionId, ref, { group: options.group, preview: false });
  }
}

/**
 * Ctrl+` 终端快捷键：
 * 1) 面板已开且聚焦组当前激活的是终端 → 收起面板；
 * 2) 当前会话已有终端标签 → 展开面板并激活最近一个终端标签；
 * 3) 工作区已有未退出 PTY → 直接附着到新标签，否则新建 PTY 并打开标签。
 */
export async function toggleTerminalShortcut(sessionId: string): Promise<void> {
  const panel = selectSessionPanel(usePanel.getState(), sessionId);
  const active = getActiveTab(panel);
  if (panel.open && active?.ref.kind === "terminal") {
    usePanel.getState().setOpen(sessionId, false);
    return;
  }
  // 优先回到当前会话已打开的终端标签（优先当前聚焦组）。
  const order: GroupId[] =
    panel.focusedGroup === "secondary" ? ["secondary", "primary"] : ["primary", "secondary"];
  for (const gid of order) {
    const grp = panel.groups[gid];
    const recent = [...grp.mru]
      .reverse()
      .find((key) => grp.tabs.some((tab) => tab.key === key && tab.ref.kind === "terminal"));
    if (recent) {
      usePanel.getState().activateTab(sessionId, recent);
      return;
    }
  }
  const cwd = sessionCwd(sessionId);
  if (!cwd) {
    usePanel.getState().openLauncher(sessionId);
    return;
  }
  const cached = useTerminals.getState().byCwd[cwd]?.items;
  const items = cached && cached.length > 0 ? cached : await refreshTerminals(cwd, false);
  const alive = [...items].reverse().find((item) => !item.exited);
  if (alive) {
    usePanel
      .getState()
      .openTab(sessionId, { kind: "terminal", ptyId: alive.id }, { preview: false });
    return;
  }
  await openNewTerminalTab(sessionId, cwd);
}

/** 打开 Workflow 运行列表标签并刷新列表。 */
export function openWorkflowRunsTab(sessionId: string, group?: GroupId): void {
  usePanel.getState().openTab(sessionId, { kind: "workflows" }, { group, preview: false });
  if (sessionId === "draft-session") return;
  void workflowRuns(sessionId)
    .then((runs) => setWorkflowRunList(sessionId, runs))
    .catch((error) => toast.error(t("slash.runs_failed", { error: String(error) })));
}

/** 打开指定 Workflow 运行详情标签并拉取快照。 */
export function openWorkflowRunTab(sessionId: string, runId: string, preview = false): void {
  usePanel.getState().openTab(sessionId, { kind: "workflow", runId }, { preview });
  if (sessionId === "draft-session") return;
  void openWorkflowRun(sessionId, runId).catch((error) =>
    toast.error(t("wfr.act_failed", { label: t("wfr.open"), error: String(error) })),
  );
}

/** 在检查面板以标签打开子代理视图。 */
export function openAgentTab(
  sessionId: string,
  agentId: string,
  preview = true,
  group?: GroupId,
): void {
  usePanel.getState().openTab(sessionId, { kind: "agent", agentId }, { preview, group });
}

/** 在侧面板内原地切换当前子代理标签的目标代理；目标已开成独立标签时直接激活，避免重复标签。 */
export function switchAgentTabTarget(
  sessionId: string,
  currentAgentId: string,
  nextAgentId: string,
): void {
  if (currentAgentId === nextAgentId) return;
  const panel = selectSessionPanel(usePanel.getState(), sessionId);
  const nextKey = `agent:${nextAgentId}`;
  const alreadyOpen =
    panel.groups.primary.tabs.some((tab) => tab.key === nextKey) ||
    panel.groups.secondary.tabs.some((tab) => tab.key === nextKey);
  if (alreadyOpen) {
    usePanel.getState().activateTab(sessionId, nextKey);
    return;
  }
  usePanel
    .getState()
    .replaceTabRef(sessionId, `agent:${currentAgentId}`, { kind: "agent", agentId: nextAgentId });
}

/** 若右侧聚焦组正停留在同一个子代理标签，切回最近一个其他工具标签避免双份重复显示。 */
function demoteDuplicateRightAgentTab(rootSessionId: string, agentId: string): void {
  const panel = selectSessionPanel(usePanel.getState(), rootSessionId);
  if (!panel.open) return;
  const selfKey = `agent:${agentId}`;
  const group = panel.groups[panel.focusedGroup];
  if (group.active !== selfKey) return;
  const fallback = [...group.mru]
    .reverse()
    .find((key) => key !== selfKey && group.tabs.some((tab) => tab.key === key));
  if (fallback) {
    usePanel.getState().activateTab(rootSessionId, fallback);
  }
}

/** 沿 parent_session_id 向上回溯找到顶层根会话 ID（兼容嵌套子代理）。 */
export function rootSessionOf(sessionId: string): string {
  const bySession = useTranscript.getState().bySession;
  let current = sessionId;
  const seen = new Set<string>();
  while (current && !seen.has(current)) {
    seen.add(current);
    const parent = bySession[current]?.info.parent_session_id;
    if (!parent) break;
    current = parent;
  }
  return current;
}

/**
 * 在主舞台以 Full View 聚焦查看子代理，保留根会话的左侧选中与右侧检查工作台。
 * 若右侧聚焦组正停留在同一个子代理标签，顺手切回最近一个其他工具标签避免双份重复显示。
 */
export function focusSubagentInMain(rootSessionId: string, agentId: string): void {
  useUi.getState().set({ overviewOpen: false });
  pushSubagentFocus(rootSessionId, agentId);
  void loadReadOnlySession(agentId).catch(() => undefined);
  demoteDuplicateRightAgentTab(rootSessionId, agentId);
}

/** 在当前聚焦层级原地切换到兄弟子代理（保持面包屑深度不变）。 */
export function switchFocusedSubagent(rootSessionId: string, agentId: string): void {
  useUi.getState().set({ overviewOpen: false });
  replaceSubagentFocusTop(rootSessionId, agentId);
  void loadReadOnlySession(agentId).catch(() => undefined);
  demoteDuplicateRightAgentTab(rootSessionId, agentId);
}

/**
 * 从任意对话流（根会话或子代理会话）跳转到目标子代理的 Full View：
 * 同父兄弟走原地替换，避免面包屑出现无意义的 `siblingA › siblingB` 假嵌套；
 * 下级子代理走压栈钻取。
 */
export function navigateToSubagent(currentSessionId: string, targetAgentId: string): void {
  const root = rootSessionOf(currentSessionId);
  const stack = useUi.getState().focusedAgents[root] ?? [];
  if (stack.length > 0) {
    const activeParent = stack.length > 1 ? stack[stack.length - 2] : root;
    const isSibling = Boolean(
      useTranscript.getState().bySession[activeParent]?.agents[targetAgentId],
    );
    if (isSibling) {
      switchFocusedSubagent(root, targetAgentId);
      return;
    }
  }
  focusSubagentInMain(root, targetAgentId);
}

/** 在 Full View 下按统一排序顺序循环切换兄弟子代理（Alt+[ / Alt+]）。 */
export function cycleFocusedSubagent(rootSessionId: string, delta: -1 | 1): boolean {
  const stack = useUi.getState().focusedAgents[rootSessionId];
  if (!stack || stack.length === 0) return false;
  const currentId = stack[stack.length - 1];
  const parentId = stack.length > 1 ? stack[stack.length - 2] : rootSessionId;
  const siblings = sortSubagents(
    Object.values(useTranscript.getState().bySession[parentId]?.agents ?? {}),
  );
  if (siblings.length <= 1) return false;
  const index = siblings.findIndex((item) => item.id === currentId);
  const next = siblings[(Math.max(index, 0) + delta + siblings.length) % siblings.length];
  if (!next || next.id === currentId) return false;
  switchFocusedSubagent(rootSessionId, next.id);
  return true;
}

/** 从 Full View 收回到右侧面板，并恢复主舞台到父会话。 */
export function dockSubagentToPanel(rootSessionId: string, agentId: string): void {
  clearSubagentFocus(rootSessionId);
  openAgentTab(rootSessionId, agentId, false);
}
