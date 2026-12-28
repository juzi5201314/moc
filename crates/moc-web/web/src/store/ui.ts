// 全局浮层状态：对话框、命令面板、模型选择器。只在内存里，不持久化。

import { create } from "zustand";
import type { FsDirEntry } from "@/protocol/types";

export type SettingsSection =
  | "general"
  | "network"
  | "providers"
  | "roles"
  | "pricing"
  | "swarm"
  | "instructions"
  | "skills"
  | "tools"
  | "browser"
  | "sandbox"
  | "worktrees"
  | "context"
  | "session"
  | "mcp"
  | "plugins"
  | "advanced"
  | "shortcuts"
  | "image_playground";

export type UiState = {
  /** 技能维护占用前台；不写 transcript 或持久化状态。 */
  skillsWorking: string | null;
  /** 正在发起或等待 `session/compact` 的会话集合，用于按钮防重入与状态展示。 */
  compactingSessions: Record<string, true>;
  /** 浏览 core 所在机器：给 `onPickFiles` 时是多选文件模式，否则只选目录。 */
  folderPicker: {
    open: boolean;
    start?: string;
    onPick?: (path: string) => void;
    onPickFiles?: (files: FsDirEntry[]) => void;
  };
  settings: { open: boolean; section?: SettingsSection };
  /** 受管工作树管理器弹窗（`/worktree` 与侧栏入口）。 */
  worktrees: { open: boolean; cwd?: string };
  palette: boolean;
  /** Ctrl+P 工作区文件快速打开浮层。 */
  quickOpen: boolean;
  /** 打开模型选择器的会话；由 composer 渲染。 */
  modelPicker: string | null;
  /** 删除确认对话框的目标会话。 */
  confirmDelete: { id: string; title: string } | null;
  /** 删除工作区确认对话框的目标目录。 */
  confirmDeleteWorkspace: { cwd: string } | null;
  /** 当前打开的实际工具列表弹窗所属会话。 */
  toolsSession: string | null;
  /** 特性开关一览（/features）。 */
  features: boolean;
  /** 环境诊断（/doctor）。 */
  doctor: boolean;
  /** 进程资源监控（/monitor）。 */
  monitor: boolean;
  focusComposer: number;
  /** 旁路输入框聚焦请求计数。 */
  focusBtw: number;
  /** 会话状态单浮层（总览及 Usage / MCP / Skills / /agents 原地子视图）。 */
  statusPopover: {
    sessionId: string;
    kind: "session" | "usage" | "agents" | "mcp" | "skills";
  } | null;
  /** 统一上下文总览与来源阅读面板。 */
  contextDialog: string | null;
  /** 右上角会话 Overview Panel 浮层开关（Alt+O 切换）。 */
  overviewOpen: boolean;
  /** 主舞台内聚焦查看的子代理路径栈（按根会话 ID 分桶，不持久化）。 */
  focusedAgents: Record<string, string[]>;
  set: (patch: Partial<Omit<UiState, "set">>) => void;
};

export const useUi = create<UiState>()((set) => ({
  skillsWorking: null,
  compactingSessions: {},
  folderPicker: { open: false },
  settings: { open: false },
  worktrees: { open: false },
  palette: false,
  quickOpen: false,
  modelPicker: null,
  confirmDelete: null,
  confirmDeleteWorkspace: null,
  toolsSession: null,
  features: false,
  doctor: false,
  monitor: false,
  focusComposer: 0,
  focusBtw: 0,
  statusPopover: null,
  contextDialog: null,
  overviewOpen: false,
  focusedAgents: {},
  set: (patch) => set(patch),
}));

/** 主舞台压入聚焦子代理：已在栈中时截断到该层，避免重复压栈。 */
export function pushSubagentFocus(rootSessionId: string, agentId: string): void {
  if (!rootSessionId || rootSessionId === "draft-session" || rootSessionId === agentId) return;
  useUi.setState((state) => {
    const current = state.focusedAgents[rootSessionId] ?? [];
    if (current.at(-1) === agentId) return state;
    const existing = current.indexOf(agentId);
    const next = existing >= 0 ? current.slice(0, existing + 1) : [...current, agentId];
    return { focusedAgents: { ...state.focusedAgents, [rootSessionId]: next } };
  });
}

/** 在同层级原地替换当前聚焦子代理（兄弟间切换不增加面包屑深度）。 */
export function replaceSubagentFocusTop(rootSessionId: string, agentId: string): void {
  if (!rootSessionId || rootSessionId === "draft-session" || rootSessionId === agentId) return;
  useUi.setState((state) => {
    const current = state.focusedAgents[rootSessionId] ?? [];
    if (current.at(-1) === agentId) return state;
    const next = current.length > 0 ? [...current.slice(0, -1), agentId] : [agentId];
    return { focusedAgents: { ...state.focusedAgents, [rootSessionId]: next } };
  });
}

/** 退出一层或回退到指定层级的聚焦子代理；`toIndex < 0` 或弹空后回到根会话。 */
export function popSubagentFocus(rootSessionId: string, toIndex?: number): void {
  useUi.setState((state) => {
    const current = state.focusedAgents[rootSessionId];
    if (!current || current.length === 0) return state;
    const next =
      toIndex === undefined
        ? current.slice(0, -1)
        : toIndex < 0
          ? []
          : current.slice(0, toIndex + 1);
    if (next.length === 0) {
      const { [rootSessionId]: _, ...rest } = state.focusedAgents;
      return { focusedAgents: rest };
    }
    return { focusedAgents: { ...state.focusedAgents, [rootSessionId]: next } };
  });
}

/** 清除某根会话的主舞台子代理聚焦态。 */
export function clearSubagentFocus(rootSessionId: string): void {
  popSubagentFocus(rootSessionId, -1);
}

/** 有模态浮层打开时暂停队列派发（设置）。 */
export function dispatchPaused(state: UiState): boolean {
  return state.settings.open || state.skillsWorking !== null;
}

export function requestComposerFocus(): void {
  useUi.setState((state) => ({ focusComposer: state.focusComposer + 1 }));
}

export function openSettings(section?: SettingsSection): void {
  useUi.setState({ settings: { open: true, section } });
}
