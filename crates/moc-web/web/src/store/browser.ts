// 会话级浏览器运行态与 AI 视觉动作轨迹：
// 订阅 `session/update` 的 `browser_state_changed` 与 `browser_action_hint`，
// 并在浏览器首次激活或需要人工介入（waiting_for_user）时自动展开 Inspector Browser 标签。

import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type {
  BrowserActionHint,
  BrowserControlAction,
  BrowserControlResult,
  BrowserStateSnapshot,
} from "@/protocol/types";
import { usePanel } from "@/store/panel";
import { registerSessionCleanup } from "@/store/session-cleanup";
import { subscribeSessionUpdate } from "@/store/subscriptions";
import { useTabs } from "@/store/tabs";

const MAX_STEPS = 30;

export type BrowserConsoleEntry = { level: string; text: string; at_ms: number };
export type BrowserNetworkEntry = {
  url: string;
  method: string;
  status: number | null;
  error: string;
  at_ms: number;
};

export type BrowserStep = BrowserActionHint & { id: number };

export type BrowserSessionView = {
  state: BrowserStateSnapshot | null;
  lastHint: BrowserActionHint | null;
  steps: BrowserStep[];
  console: (BrowserConsoleEntry & { id: number })[];
  network: (BrowserNetworkEntry & { id: number })[];
  /** 当前活跃周期内是否已经自动展开过 Inspector 标签（避免用户手动关闭后被反复弹出）。 */
  autoOpened: boolean;
};

let nextStepId = 1;
let nextLogId = 1;

type BrowserStore = {
  bySession: Record<string, BrowserSessionView>;
  applyState: (sessionId: string, state: BrowserStateSnapshot, fromRpc?: boolean) => void;
  applyHint: (sessionId: string, hint: BrowserActionHint) => void;
  clearSteps: (sessionId: string) => void;
  appendConsole: (sessionId: string, entry: BrowserConsoleEntry) => void;
  appendNetwork: (sessionId: string, entry: BrowserNetworkEntry) => void;
  replaceLogs: (
    sessionId: string,
    console: BrowserConsoleEntry[],
    network: BrowserNetworkEntry[],
  ) => void;
  dropSession: (sessionId: string) => void;
};

function emptyView(): BrowserSessionView {
  return { state: null, lastHint: null, steps: [], console: [], network: [], autoOpened: false };
}

export const useBrowser = create<BrowserStore>()((set) => ({
  bySession: {},
  appendConsole: (sessionId, entry) =>
    set((store) => {
      const view = store.bySession[sessionId] ?? emptyView();
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: {
            ...view,
            console: [...view.console.slice(-99), { ...entry, id: nextLogId++ }],
          },
        },
      };
    }),
  appendNetwork: (sessionId, entry) =>
    set((store) => {
      const view = store.bySession[sessionId] ?? emptyView();
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: {
            ...view,
            network: [...view.network.slice(-99), { ...entry, id: nextLogId++ }],
          },
        },
      };
    }),
  replaceLogs: (sessionId, console, network) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: {
          ...(store.bySession[sessionId] ?? emptyView()),
          console: console.slice(-100).map((entry) => ({ ...entry, id: nextLogId++ })),
          network: network.slice(-100).map((entry) => ({ ...entry, id: nextLogId++ })),
        },
      },
    })),
  applyState: (sessionId, nextState, fromRpc = false) => {
    let shouldOpen = false;
    set((store) => {
      const prev = store.bySession[sessionId] ?? emptyView();
      const wasActive = prev.state?.active ?? false;
      const wasWaiting = prev.state?.control_mode === "waiting_for_user";
      const isWaiting = nextState.control_mode === "waiting_for_user";
      const resetCycle = !nextState.active;
      const firstActive = nextState.active && !wasActive && !prev.autoOpened;
      const enteredWaiting = isWaiting && !wasWaiting;
      shouldOpen = fromRpc && (firstActive || enteredWaiting);
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: {
            ...prev,
            state: nextState,
            autoOpened: resetCycle ? false : prev.autoOpened || shouldOpen,
            lastHint: nextState.active ? prev.lastHint : null,
          },
        },
      };
    });
    if (shouldOpen && useTabs.getState().active === sessionId) {
      usePanel.getState().openTab(sessionId, { kind: "browser" });
    }
  },
  applyHint: (sessionId, hint) => {
    set((store) => {
      const prev = store.bySession[sessionId] ?? emptyView();
      const last = prev.steps.at(-1);
      // 同一毫秒同标签去重（WS 与 session/update 双路同时到达时避免重复记录）
      const duplicate =
        last &&
        last.timestamp_ms === hint.timestamp_ms &&
        last.label === hint.label &&
        last.action === hint.action;
      const steps = duplicate
        ? prev.steps
        : [...prev.steps.slice(-(MAX_STEPS - 1)), { ...hint, id: nextStepId++ }];
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: {
            ...prev,
            lastHint: hint,
            steps,
          },
        },
      };
    });
  },
  clearSteps: (sessionId) => {
    set((store) => {
      const prev = store.bySession[sessionId];
      if (!prev) return store;
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: { ...prev, steps: [] },
        },
      };
    });
  },
  dropSession: (sessionId) => {
    set((store) => {
      if (!(sessionId in store.bySession)) return store;
      const { [sessionId]: _, ...rest } = store.bySession;
      return { bySession: rest };
    });
  },
}));

/** 调用 `browser/control` RPC 并同步更新本地 store。 */
export async function controlBrowser(
  sessionId: string,
  action: BrowserControlAction,
  url?: string,
): Promise<BrowserStateSnapshot> {
  const result = await rpc.call<BrowserControlResult>("browser/control", {
    session_id: sessionId,
    action,
    url,
  });
  useBrowser.getState().applyState(sessionId, result.state, false);
  return result.state;
}

// 启动即注册有序会话更新监听，保证 Browser 标签未打开时也能捕捉首次激活与人工暂停。
subscribeSessionUpdate(({ session_id, update }) => {
  if (update.type === "browser_state_changed") {
    useBrowser.getState().applyState(session_id, update.state, true);
  } else if (update.type === "browser_action_hint") {
    useBrowser.getState().applyHint(session_id, update.hint);
  }
});

registerSessionCleanup((sessionId) => useBrowser.getState().dropSession(sessionId));
