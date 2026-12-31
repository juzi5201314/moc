// 会话级浏览器运行态、AI 视觉动作轨迹、交互弹窗/下载/元素拾取及与聊天草稿区的协作桥。

import { nanoid } from "nanoid";
import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type {
  BrowserActionHint,
  BrowserControlAction,
  BrowserControlResult,
  BrowserStateSnapshot,
} from "@/protocol/types";
import { useComposer } from "@/store/composer";
import { usePanel } from "@/store/panel";
import { registerSessionCleanup } from "@/store/session-cleanup";
import { subscribeSessionUpdate } from "@/store/subscriptions";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";

const MAX_STEPS = 40;
const HISTORY_STORAGE_KEY = "moc.browser.history.v1";
const MAX_HISTORY_ENTRIES = 60;

export type BrowserConsoleEntry = { level: string; text: string; at_ms: number };
export type BrowserNetworkEntry = {
  url: string;
  method: string;
  status: number | null;
  error: string;
  at_ms: number;
};

export type BrowserNetworkRequestEntry = {
  request_id: string;
  url: string;
  method: string;
  resource_type: string;
  status: number | null;
  ok: boolean;
  error: string | null;
  duration_ms: number | null;
  request_headers: [string, string][];
  response_headers: [string, string][];
  at_ms: number;
};

export type BrowserDialogInfo = {
  id: string;
  dialog_type: string;
  message: string;
  default_prompt: string;
  url: string;
  has_browser_handler: boolean;
};

export type BrowserFileChooserInfo = {
  chooser_id: string;
  mode: string;
  multiple: boolean;
  backend_node_id?: number | null;
  frame_id?: string | null;
};

export type BrowserDownloadEntry = {
  id: string;
  filename: string;
  url: string;
  total_bytes: number;
  received_bytes: number;
  state: "in_progress" | "completed" | "cancelled" | "blocked";
  saved_path: string | null;
  error: string | null;
  at_ms: number;
};

export type BrowserContextMenuInfo = {
  x: number;
  y: number;
  link_url: string | null;
  image_url: string | null;
  selection_text: string | null;
  editable: boolean;
  can_go_back: boolean;
  can_go_forward: boolean;
  page_url: string;
};

export type BrowserFindResult = {
  query: string;
  total: number;
  current: number;
};

export type BrowserInspectHoverInfo = {
  found: boolean;
  tag: string;
  role: string | null;
  name: string | null;
  locator: string;
  x: number;
  y: number;
  width: number;
  height: number;
};

export type BrowserInspectPickInfo = {
  found: boolean;
  tag: string;
  role: string | null;
  name: string | null;
  text: string | null;
  locator: string;
  url: string;
  x: number;
  y: number;
  width: number;
  height: number;
  screenshot_png_base64: string | null;
};

export type BrowserHistoryEntry = {
  url: string;
  title: string;
  visitedAt: number;
};

export type BrowserStep = BrowserActionHint & { id: number };

export type BrowserSessionView = {
  state: BrowserStateSnapshot | null;
  lastHint: BrowserActionHint | null;
  steps: BrowserStep[];
  console: (BrowserConsoleEntry & { id: number })[];
  network: (BrowserNetworkEntry & { id: number })[];
  requests: (BrowserNetworkRequestEntry & { id: number })[];
  cssCursor: string;
  pendingDialog: BrowserDialogInfo | null;
  pendingFileChooser: BrowserFileChooserInfo | null;
  downloads: BrowserDownloadEntry[];
  contextMenu: BrowserContextMenuInfo | null;
  findResult: BrowserFindResult | null;
  inspectMode: boolean;
  inspectHover: BrowserInspectHoverInfo | null;
  /** 当前活跃周期内是否已经自动展开过 Inspector 标签（避免用户手动关闭后被反复弹出）。 */
  autoOpened: boolean;
};

let nextStepId = 1;
let nextLogId = 1;

function loadHistory(): BrowserHistoryEntry[] {
  try {
    const raw = localStorage.getItem(HISTORY_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter(
        (item): item is BrowserHistoryEntry =>
          item && typeof item.url === "string" && typeof item.title === "string",
      )
      .slice(0, MAX_HISTORY_ENTRIES);
  } catch {
    return [];
  }
}

function saveHistory(entries: BrowserHistoryEntry[]) {
  try {
    localStorage.setItem(
      HISTORY_STORAGE_KEY,
      JSON.stringify(entries.slice(0, MAX_HISTORY_ENTRIES)),
    );
  } catch {
    /* 存储配额满或隐私模式忽略 */
  }
}

type BrowserStore = {
  bySession: Record<string, BrowserSessionView>;
  history: BrowserHistoryEntry[];
  applyState: (sessionId: string, state: BrowserStateSnapshot, fromRpc?: boolean) => void;
  applyHint: (sessionId: string, hint: BrowserActionHint) => void;
  clearSteps: (sessionId: string) => void;
  appendConsole: (sessionId: string, entry: BrowserConsoleEntry) => void;
  appendNetwork: (sessionId: string, entry: BrowserNetworkEntry) => void;
  appendNetworkRequest: (sessionId: string, entry: BrowserNetworkRequestEntry) => void;
  replaceLogs: (
    sessionId: string,
    console: BrowserConsoleEntry[],
    network: BrowserNetworkEntry[],
    requests?: BrowserNetworkRequestEntry[],
  ) => void;
  setCssCursor: (sessionId: string, cursor: string) => void;
  setPendingDialog: (sessionId: string, dialog: BrowserDialogInfo | null) => void;
  setPendingFileChooser: (sessionId: string, chooser: BrowserFileChooserInfo | null) => void;
  upsertDownload: (sessionId: string, entry: BrowserDownloadEntry) => void;
  replaceDownloads: (sessionId: string, entries: BrowserDownloadEntry[]) => void;
  setContextMenu: (sessionId: string, info: BrowserContextMenuInfo | null) => void;
  setFindResult: (sessionId: string, result: BrowserFindResult | null) => void;
  setInspectMode: (sessionId: string, enabled: boolean) => void;
  setInspectHover: (sessionId: string, info: BrowserInspectHoverInfo | null) => void;
  recordHistory: (url: string, title?: string) => void;
  dropSession: (sessionId: string) => void;
};

function emptyView(): BrowserSessionView {
  return {
    state: null,
    lastHint: null,
    steps: [],
    console: [],
    network: [],
    requests: [],
    cssCursor: "default",
    pendingDialog: null,
    pendingFileChooser: null,
    downloads: [],
    contextMenu: null,
    findResult: null,
    inspectMode: false,
    inspectHover: null,
    autoOpened: false,
  };
}

export const useBrowser = create<BrowserStore>()((set) => ({
  bySession: {},
  history: loadHistory(),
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
  appendNetworkRequest: (sessionId, entry) =>
    set((store) => {
      const view = store.bySession[sessionId] ?? emptyView();
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: {
            ...view,
            requests: [...view.requests.slice(-99), { ...entry, id: nextLogId++ }],
          },
        },
      };
    }),
  replaceLogs: (sessionId, consoleEntries, networkEntries, requests = []) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: {
          ...(store.bySession[sessionId] ?? emptyView()),
          console: consoleEntries.slice(-100).map((entry) => ({ ...entry, id: nextLogId++ })),
          network: networkEntries.slice(-100).map((entry) => ({ ...entry, id: nextLogId++ })),
          requests: requests.slice(-100).map((entry) => ({ ...entry, id: nextLogId++ })),
        },
      },
    })),
  setCssCursor: (sessionId, cursor) =>
    set((store) => {
      const view = store.bySession[sessionId] ?? emptyView();
      if (view.cssCursor === cursor) return store;
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: { ...view, cssCursor: cursor },
        },
      };
    }),
  setPendingDialog: (sessionId, dialog) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: { ...(store.bySession[sessionId] ?? emptyView()), pendingDialog: dialog },
      },
    })),
  setPendingFileChooser: (sessionId, chooser) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: {
          ...(store.bySession[sessionId] ?? emptyView()),
          pendingFileChooser: chooser,
        },
      },
    })),
  upsertDownload: (sessionId, entry) =>
    set((store) => {
      const view = store.bySession[sessionId] ?? emptyView();
      const idx = view.downloads.findIndex((d) => d.id === entry.id);
      const next =
        idx >= 0
          ? view.downloads.map((d, i) => (i === idx ? entry : d))
          : [entry, ...view.downloads.slice(0, 39)];
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: { ...view, downloads: next },
        },
      };
    }),
  replaceDownloads: (sessionId, entries) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: {
          ...(store.bySession[sessionId] ?? emptyView()),
          downloads: [...entries].reverse().slice(0, 40),
        },
      },
    })),
  setContextMenu: (sessionId, info) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: { ...(store.bySession[sessionId] ?? emptyView()), contextMenu: info },
      },
    })),
  setFindResult: (sessionId, result) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: { ...(store.bySession[sessionId] ?? emptyView()), findResult: result },
      },
    })),
  setInspectMode: (sessionId, enabled) =>
    set((store) => {
      const view = store.bySession[sessionId] ?? emptyView();
      return {
        bySession: {
          ...store.bySession,
          [sessionId]: {
            ...view,
            inspectMode: enabled,
            inspectHover: enabled ? view.inspectHover : null,
          },
        },
      };
    }),
  setInspectHover: (sessionId, info) =>
    set((store) => ({
      bySession: {
        ...store.bySession,
        [sessionId]: { ...(store.bySession[sessionId] ?? emptyView()), inspectHover: info },
      },
    })),
  recordHistory: (url, title = "") =>
    set((store) => {
      if (!/^https?:\/\//i.test(url)) return store;
      const filtered = store.history.filter((entry) => entry.url !== url);
      const next: BrowserHistoryEntry[] = [
        { url, title: title || url, visitedAt: Date.now() },
        ...filtered,
      ].slice(0, MAX_HISTORY_ENTRIES);
      saveHistory(next);
      return { history: next };
    }),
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
      let history = store.history;
      if (nextState.active && /^https?:\/\//i.test(nextState.url)) {
        const existing = store.history[0];
        if (!existing || existing.url !== nextState.url || existing.title !== nextState.title) {
          history = [
            { url: nextState.url, title: nextState.title || nextState.url, visitedAt: Date.now() },
            ...store.history.filter((e) => e.url !== nextState.url),
          ].slice(0, MAX_HISTORY_ENTRIES);
          saveHistory(history);
        }
      }
      return {
        history,
        bySession: {
          ...store.bySession,
          [sessionId]: {
            ...prev,
            state: nextState,
            autoOpened: resetCycle ? false : prev.autoOpened || shouldOpen,
            lastHint: nextState.active ? prev.lastHint : null,
            pendingDialog: nextState.active ? prev.pendingDialog : null,
            pendingFileChooser: nextState.active ? prev.pendingFileChooser : null,
            inspectMode: nextState.active ? prev.inspectMode : false,
            inspectHover: nextState.active ? prev.inspectHover : null,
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

/** 把浏览器视口截图添加到当前会话的聊天输入框草稿中，并附带 `#N` 图片引用。 */
export function attachBrowserScreenshotToComposer(
  sessionId: string,
  payload: { data_base64: string; url?: string; title?: string },
): number {
  const composer = useComposer.getState();
  const prev = composer.drafts[sessionId];
  const label = (payload.title || "browser-screenshot")
    .replace(/[^a-zA-Z0-9\u4e00-\u9fa5_-]+/g, "-")
    .slice(0, 32);
  const nextIndex = composer.addImage(
    sessionId,
    {
      id: nanoid(),
      name: `${label || "browser"}.png`,
      source: { Base64: { media_type: "image/png", data: payload.data_base64 } },
    },
    useTranscript.getState().bySession[sessionId]?.userImageCount,
  );
  const ref = `#${nextIndex}`;
  const note = payload.url ? `${ref} (${payload.url})` : ref;
  const currentText = prev?.text ?? "";
  composer.setText(sessionId, currentText ? `${currentText}\n${note} ` : `${note} `);
  return nextIndex;
}

/** 把 Inspect 拾取到的页面元素（稳定定位器 + 元素局部截图）插入聊天草稿区。 */
export function attachBrowserElementToComposer(
  sessionId: string,
  info: BrowserInspectPickInfo,
): void {
  const composer = useComposer.getState();
  const prev = composer.drafts[sessionId];
  let refPrefix = "";
  if (info.screenshot_png_base64) {
    const nextIndex = composer.addImage(
      sessionId,
      {
        id: nanoid(),
        name: `element-${info.tag || "node"}.png`,
        source: { Base64: { media_type: "image/png", data: info.screenshot_png_base64 } },
      },
      useTranscript.getState().bySession[sessionId]?.userImageCount,
    );
    refPrefix = `#${nextIndex} `;
  }
  const descParts = [`<${info.tag}>`];
  if (info.role) descParts.push(`role=${info.role}`);
  if (info.name) descParts.push(JSON.stringify(info.name));
  const snippet = `${refPrefix}Browser element ${descParts.join(" ")} — \`${info.locator}\` (${info.url})`;
  const currentText = prev?.text ?? "";
  composer.setText(sessionId, currentText ? `${currentText}\n${snippet}\n` : `${snippet}\n`);
}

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
