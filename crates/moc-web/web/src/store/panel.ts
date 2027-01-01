// 会话级右侧工作台（Inspector）状态：统一标签模型、预览/固定语义、上下分屏、
// Explorer 侧栏、最近关闭栈与按会话 localStorage 持久化。
// 本 store 保持对 files/terminal 的零依赖，带副作用的打开/关闭由 panel-actions.ts 协调。

import { create } from "zustand";
import { type FileTarget, normalizeFsPath } from "@/lib/file-target";
import { readLegacyInspectorTab } from "./layout";

export type GroupId = "primary" | "secondary";

export type TabRef =
  | { kind: "file"; target: FileTarget }
  | { kind: "diff"; path: string }
  | { kind: "changes" }
  | { kind: "terminal"; ptyId: number }
  | { kind: "browser" }
  | { kind: "btw" }
  | { kind: "jobs" }
  | { kind: "swarm" }
  | { kind: "turbo" }
  | { kind: "agent"; agentId: string };

export type PanelTab = {
  ref: TabRef;
  key: string;
  /** 预览标签（斜体）：每组最多一个；双击、编辑或拖动后转正。 */
  preview: boolean;
  /** 固定标签：排在组内最前，不随「关闭其他/右侧」误关。 */
  pinned: boolean;
};

export type PanelGroup = {
  id: GroupId;
  tabs: PanelTab[];
  active: string | null;
  /** 最近访问顺序（最晚在末尾），供关闭后回退激活与循环切换。 */
  mru: string[];
  /** 当前组是否正在展示「新标签页（Launcher）」：不在标签条中占位，打开实际标签或切换后自动退出。 */
  launcher: boolean;
};

export type ExplorerView = "files" | "changes" | null;

export type SessionPanel = {
  open: boolean;
  maximized: boolean;
  split: "none" | "vertical";
  /** 垂直分屏时 primary 组占比（20–80，默认 55）。 */
  splitRatio: number;
  focusedGroup: GroupId;
  groups: Record<GroupId, PanelGroup>;
  explorer: ExplorerView;
  /** 最近关闭栈（LIFO，上限 MAX_CLOSED）。 */
  closed: TabRef[];
};

const STORAGE_KEY = "moc-web-panel-v1";
const MAX_PERSISTED_SESSIONS = 100;
const MAX_CLOSED = 20;
const DEFAULT_SPLIT_RATIO = 55;

function fileTargetKey(target: FileTarget): string {
  return target.kind === "fs" ? `fs:${target.path}` : `res:${target.uri}`;
}

export function tabKey(ref: TabRef): string {
  switch (ref.kind) {
    case "file":
      return `file:${fileTargetKey(ref.target)}`;
    case "diff":
      return `diff:${ref.path}`;
    case "changes":
      return "changes";
    case "terminal":
      return `terminal:${ref.ptyId}`;
    case "browser":
      return "browser";
    case "btw":
      return "btw";
    case "jobs":
      return "jobs";
    case "swarm":
      return "swarm";
    case "turbo":
      return "turbo";
    case "agent":
      return `agent:${ref.agentId}`;
  }
}

function emptyGroup(id: GroupId): PanelGroup {
  return { id, tabs: [], active: null, mru: [], launcher: false };
}

function clampRatio(ratio: number): number {
  if (!Number.isFinite(ratio)) return DEFAULT_SPLIT_RATIO;
  return Math.max(20, Math.min(80, Math.round(ratio)));
}

function makeTab(ref: TabRef, preview: boolean, pinned = false): PanelTab {
  return { ref, key: tabKey(ref), preview: pinned ? false : preview, pinned };
}

/** 保持不变量：pinned 标签永远排在组内最前面，preview 槽位每组最多一个。 */
function normalizeGroup(group: PanelGroup): PanelGroup {
  const seen = new Set<string>();
  const pinned: PanelTab[] = [];
  const rest: PanelTab[] = [];
  let previewUsed = false;
  for (const item of group.tabs) {
    const key = tabKey(item.ref);
    if (seen.has(key)) continue;
    seen.add(key);
    if (item.pinned) {
      pinned.push({ ...item, key, pinned: true, preview: false });
    } else {
      const preview = item.preview && !previewUsed;
      if (preview) previewUsed = true;
      rest.push({ ...item, key, pinned: false, preview });
    }
  }
  const tabs = [...pinned, ...rest];
  const valid = new Set(tabs.map((item) => item.key));
  const mru = group.mru.filter((key, index) => valid.has(key) && group.mru.indexOf(key) === index);
  for (const item of tabs) {
    if (!mru.includes(item.key)) mru.unshift(item.key);
  }
  const active = group.active && valid.has(group.active) ? group.active : (mru.at(-1) ?? null);
  const launcher = Boolean(group.launcher);
  if (active && mru.at(-1) !== active) {
    const filtered = mru.filter((key) => key !== active);
    filtered.push(active);
    return { id: group.id, tabs, active, mru: filtered, launcher };
  }
  return { id: group.id, tabs, active, mru, launcher };
}

/** 维护分屏不变量：secondary 为空（无标签且未展示 launcher）时收起分屏；primary 空而 secondary 非空时提升 secondary。 */
function normalizePanel(panel: SessionPanel): SessionPanel {
  let primary = normalizeGroup(panel.groups.primary);
  let secondary = normalizeGroup(panel.groups.secondary);
  let split = panel.split;
  let focusedGroup = panel.focusedGroup;
  const primaryEmpty = primary.tabs.length === 0 && !primary.launcher;
  const secondaryEmpty = secondary.tabs.length === 0 && !secondary.launcher;

  if (split === "vertical") {
    if (secondaryEmpty) {
      split = "none";
      focusedGroup = "primary";
    } else if (primaryEmpty) {
      primary = { ...secondary, id: "primary" };
      secondary = emptyGroup("secondary");
      split = "none";
      focusedGroup = "primary";
    }
  } else {
    if (secondary.tabs.length > 0 || secondary.launcher) {
      // 非分屏态不保留悬空 secondary 标签，全部并回 primary。
      const mergedTabs = [...primary.tabs, ...secondary.tabs];
      primary = normalizeGroup({
        ...primary,
        tabs: mergedTabs,
        mru: [...primary.mru, ...secondary.mru],
        launcher:
          mergedTabs.length === 0 ? primary.launcher || secondary.launcher : primary.launcher,
      });
      secondary = emptyGroup("secondary");
    }
    focusedGroup = "primary";
  }

  return {
    ...panel,
    split,
    splitRatio: clampRatio(panel.splitRatio),
    focusedGroup,
    groups: { primary, secondary },
    closed: panel.closed.slice(-MAX_CLOSED),
  };
}

function defaultPanelForLegacy(): SessionPanel {
  const legacy = readLegacyInspectorTab();
  const base: SessionPanel = {
    open: false,
    maximized: false,
    split: "none",
    splitRatio: DEFAULT_SPLIT_RATIO,
    focusedGroup: "primary",
    groups: { primary: emptyGroup("primary"), secondary: emptyGroup("secondary") },
    explorer: legacy === "files" ? "files" : null,
    closed: [],
  };
  if (legacy === "changes") {
    const tab = makeTab({ kind: "changes" }, false);
    return normalizePanel({
      ...base,
      explorer: "changes",
      groups: {
        primary: { id: "primary", tabs: [tab], active: tab.key, mru: [tab.key], launcher: false },
        secondary: emptyGroup("secondary"),
      },
    });
  }
  if (legacy === "btw") {
    const tab = makeTab({ kind: "btw" }, false);
    return normalizePanel({
      ...base,
      groups: {
        primary: { id: "primary", tabs: [tab], active: tab.key, mru: [tab.key], launcher: false },
        secondary: emptyGroup("secondary"),
      },
    });
  }
  if (legacy === "launcher") {
    return normalizePanel({
      ...base,
      groups: {
        primary: { ...emptyGroup("primary"), launcher: true },
        secondary: emptyGroup("secondary"),
      },
    });
  }
  return base;
}

export const DEFAULT_SESSION_PANEL: SessionPanel = {
  open: false,
  maximized: false,
  split: "none",
  splitRatio: DEFAULT_SPLIT_RATIO,
  focusedGroup: "primary",
  groups: { primary: emptyGroup("primary"), secondary: emptyGroup("secondary") },
  explorer: null,
  closed: [],
};

// ---------- 持久化编解码 ----------

type PersistedGroup = {
  tabs: { ref: TabRef; preview?: boolean; pinned?: boolean }[];
  active: string | null;
  launcher?: boolean;
};

type PersistedSession = {
  open: boolean;
  split: "none" | "vertical";
  splitRatio: number;
  focusedGroup: GroupId;
  explorer: ExplorerView;
  groups: Record<GroupId, PersistedGroup>;
};

function isValidRef(value: unknown): value is TabRef {
  if (!value || typeof value !== "object") return false;
  const raw = value as Record<string, unknown>;
  switch (raw.kind) {
    case "file": {
      const target = raw.target as Record<string, unknown> | undefined;
      if (!target || typeof target !== "object") return false;
      return (
        (target.kind === "fs" && typeof target.path === "string" && target.path.length > 0) ||
        (target.kind === "resource" && typeof target.uri === "string" && target.uri.length > 0)
      );
    }
    case "diff":
      return typeof raw.path === "string" && raw.path.length > 0;
    case "terminal":
      return typeof raw.ptyId === "number" && Number.isFinite(raw.ptyId);
    case "agent":
      return typeof raw.agentId === "string" && raw.agentId.length > 0;
    case "changes":
    case "browser":
    case "btw":
    case "jobs":
    case "swarm":
    case "turbo":
      return true;
    default:
      return false;
  }
}

function hydrateGroup(id: GroupId, raw: unknown): PanelGroup {
  if (!raw || typeof raw !== "object") return emptyGroup(id);
  const obj = raw as Partial<PersistedGroup>;
  const tabs: PanelTab[] = [];
  let active = typeof obj.active === "string" && obj.active !== "launcher" ? obj.active : null;
  let hadLegacyLauncher = false;
  if (Array.isArray(obj.tabs)) {
    for (const item of obj.tabs) {
      if (!item || typeof item !== "object") continue;
      const ref = (item as { ref?: unknown }).ref;
      // 兼容旧版持久化中把 launcher 存作普通标签的情况：移除占位项并还原为组内 launcher 态。
      if (ref && typeof ref === "object" && (ref as { kind?: unknown }).kind === "launcher") {
        hadLegacyLauncher = true;
        continue;
      }
      if (isValidRef(ref)) {
        const entry = item as { ref: TabRef; preview?: boolean; pinned?: boolean };
        // 旧标签可能把 `/` 拼到 Windows 扩展路径上；选中项也按新路径恢复。
        const restored = ref.kind === "file" ? remapRef(ref, normalizeFsPath) : ref;
        if (active === tabKey(ref)) active = tabKey(restored);
        tabs.push(makeTab(restored, Boolean(entry.preview), Boolean(entry.pinned)));
      }
    }
  }
  const launcher =
    Boolean(obj.launcher) || obj.active === "launcher" || (hadLegacyLauncher && tabs.length === 0);
  const mru = tabs.map((item) => item.key);
  if (active && mru.includes(active)) {
    mru.splice(mru.indexOf(active), 1);
    mru.push(active);
  }
  return normalizeGroup({ id, tabs, active, mru, launcher });
}

function loadPersisted(): Record<string, SessionPanel> {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return {};
    const out: Record<string, SessionPanel> = {};
    for (const [id, entry] of Object.entries(parsed as Record<string, unknown>)) {
      if (!id || id === "draft-session" || !entry || typeof entry !== "object") continue;
      const item = entry as Partial<PersistedSession>;
      const explorer: ExplorerView =
        item.explorer === "files" || item.explorer === "changes" || item.explorer === null
          ? item.explorer
          : null;
      out[id] = normalizePanel({
        open: Boolean(item.open),
        maximized: false,
        split: item.split === "vertical" ? "vertical" : "none",
        splitRatio: clampRatio(item.splitRatio ?? DEFAULT_SPLIT_RATIO),
        focusedGroup: item.focusedGroup === "secondary" ? "secondary" : "primary",
        explorer,
        groups: {
          primary: hydrateGroup("primary", item.groups?.primary),
          secondary: hydrateGroup("secondary", item.groups?.secondary),
        },
        closed: [],
      });
    }
    return out;
  } catch {
    return {};
  }
}

function savePersisted(bySession: Record<string, SessionPanel>): void {
  const entries = Object.entries(bySession)
    .filter(([id]) => id !== "draft-session")
    .slice(-MAX_PERSISTED_SESSIONS);
  const payload: Record<string, PersistedSession> = {};
  for (const [id, panel] of entries) {
    payload[id] = {
      open: panel.open,
      split: panel.split,
      splitRatio: panel.splitRatio,
      focusedGroup: panel.focusedGroup,
      explorer: panel.explorer,
      groups: {
        primary: {
          tabs: panel.groups.primary.tabs.map(({ ref, preview, pinned }) => ({
            ref,
            preview,
            pinned,
          })),
          active: panel.groups.primary.active,
          ...(panel.groups.primary.launcher ? { launcher: true } : {}),
        },
        secondary: {
          tabs: panel.groups.secondary.tabs.map(({ ref, preview, pinned }) => ({
            ref,
            preview,
            pinned,
          })),
          active: panel.groups.secondary.active,
          ...(panel.groups.secondary.launcher ? { launcher: true } : {}),
        },
      },
    };
  }
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // 隐私模式或配额不足时不影响内存操作
  }
}

function findTabLocation(
  panel: SessionPanel,
  key: string,
): { groupId: GroupId; index: number; tab: PanelTab } | null {
  for (const groupId of ["primary", "secondary"] as const) {
    const index = panel.groups[groupId].tabs.findIndex((item) => item.key === key);
    if (index >= 0) return { groupId, index, tab: panel.groups[groupId].tabs[index] };
  }
  return null;
}

function pushMru(mru: string[], key: string): string[] {
  return [...mru.filter((item) => item !== key), key];
}

function remapRef(ref: TabRef, remap: (path: string) => string): TabRef {
  if (ref.kind === "file" && ref.target.kind === "fs") {
    const next = remap(ref.target.path);
    return next === ref.target.path ? ref : { kind: "file", target: { kind: "fs", path: next } };
  }
  if (ref.kind === "diff") {
    const next = remap(ref.path);
    return next === ref.path ? ref : { kind: "diff", path: next };
  }
  return ref;
}

export type OpenTabOptions = {
  group?: GroupId;
  preview?: boolean;
  activate?: boolean;
};

export type OpenTabResult = {
  key: string;
  /** 若替换掉了同组旧预览标签，返回被替换的 ref 供调用方清理缓冲。 */
  replaced?: TabRef;
};

export type SwarmFocusRequest = {
  swarmId?: string;
  seq: number;
  nonce: number;
};

export type PanelState = {
  bySession: Record<string, SessionPanel>;
  /** 仅首次初始化时消费旧版 inspectorTab 偏好，之后新建会话走默认状态。 */
  legacyConsumed: boolean;
  /** 进程内一次性看板跳帖信号（不持久化）；供活动行点击 `#seq` 直达消息板对应帖。 */
  swarmFocus: Record<string, SwarmFocusRequest>;

  setOpen: (sessionId: string, open: boolean) => void;
  toggleOpen: (sessionId: string) => void;
  setMaximized: (sessionId: string, maximized?: boolean) => void;
  setExplorer: (sessionId: string, view: ExplorerView) => void;
  toggleExplorer: (sessionId: string, view: Exclude<ExplorerView, null>) => void;
  focusGroup: (sessionId: string, groupId: GroupId) => void;

  openLauncher: (sessionId: string, groupId?: GroupId) => void;
  closeLauncher: (sessionId: string, groupId?: GroupId) => void;
  toggleLauncher: (sessionId: string, groupId?: GroupId) => void;

  openTab: (sessionId: string, ref: TabRef, options?: OpenTabOptions) => OpenTabResult;
  activateTab: (sessionId: string, key: string) => void;
  promotePreview: (sessionId: string, key: string) => void;
  togglePinTab: (sessionId: string, key: string) => void;
  closeTab: (sessionId: string, key: string) => TabRef | null;
  replaceTabRef: (sessionId: string, oldKey: string, newRef: TabRef) => void;
  reopenClosedTab: (sessionId: string) => TabRef | null;

  reorderTab: (sessionId: string, groupId: GroupId, fromIndex: number, toIndex: number) => void;
  moveTabToGroup: (
    sessionId: string,
    key: string,
    targetGroup: GroupId,
    targetIndex?: number,
  ) => void;
  splitDown: (sessionId: string, moveKey?: string) => void;
  mergeSplit: (sessionId: string) => void;
  setSplitRatio: (sessionId: string, ratio: number) => void;

  cycleTab: (sessionId: string, delta: 1 | -1) => void;
  activateTabByIndex: (sessionId: string, index: number) => void;

  remapFilePaths: (remap: (path: string) => string, worktreeSessionId?: string) => void;
  focusSwarmPost: (sessionId: string, seq: number, swarmId?: string) => void;
  clearSwarmFocus: (sessionId: string) => void;
  migrateDraft: (newSessionId: string) => void;
  dropSession: (sessionId: string) => void;
};

export function selectSessionPanel(state: PanelState, sessionId: string): SessionPanel {
  return state.bySession[sessionId] ?? DEFAULT_SESSION_PANEL;
}

export function getActiveTab(panel: SessionPanel): PanelTab | null {
  const group = panel.groups[panel.focusedGroup];
  if (group.launcher || !group.active) return null;
  return group.tabs.find((item) => item.key === group.active) ?? null;
}

export function hasTabMatching(
  predicate: (ref: TabRef) => boolean,
  excludeSessionId?: string,
): boolean {
  const { bySession } = usePanel.getState();
  for (const [id, panel] of Object.entries(bySession)) {
    if (id === excludeSessionId) continue;
    for (const groupId of ["primary", "secondary"] as const) {
      if (panel.groups[groupId].tabs.some((tab) => predicate(tab.ref))) return true;
    }
  }
  return false;
}

const initialPersisted = loadPersisted();
let swarmFocusNonce = 0;

export const usePanel = create<PanelState>()((set, get) => {
  const ensure = (sessionId: string): SessionPanel => {
    const existing = get().bySession[sessionId];
    if (existing) return existing;
    if (!get().legacyConsumed && Object.keys(get().bySession).length === 0) {
      return defaultPanelForLegacy();
    }
    return DEFAULT_SESSION_PANEL;
  };

  const update = (
    sessionId: string,
    recipe: (panel: SessionPanel) => SessionPanel,
    persist = true,
  ) => {
    const current = ensure(sessionId);
    const next = normalizePanel(recipe(current));
    const { [sessionId]: _removed, ...rest } = get().bySession;
    // 把最近触碰的会话放到键尾，裁剪时自然保留最近活跃会话。
    const bySession = { ...rest, [sessionId]: next };
    set({ bySession, legacyConsumed: true });
    if (persist && sessionId !== "draft-session") savePersisted(bySession);
  };

  return {
    bySession: initialPersisted,
    legacyConsumed: Object.keys(initialPersisted).length > 0,
    swarmFocus: {},

    setOpen: (sessionId, open) =>
      update(sessionId, (panel) => ({
        ...panel,
        open,
        maximized: open ? panel.maximized : false,
      })),

    toggleOpen: (sessionId) =>
      update(sessionId, (panel) => ({
        ...panel,
        open: !panel.open,
        maximized: !panel.open ? panel.maximized : false,
      })),

    setMaximized: (sessionId, maximized) =>
      update(
        sessionId,
        (panel) => {
          const next = maximized ?? !panel.maximized;
          return { ...panel, open: next ? true : panel.open, maximized: next };
        },
        false,
      ),

    setExplorer: (sessionId, view) =>
      update(sessionId, (panel) => ({
        ...panel,
        open: view !== null ? true : panel.open,
        explorer: view,
      })),

    toggleExplorer: (sessionId, view) =>
      update(sessionId, (panel) => ({
        ...panel,
        open: true,
        explorer: panel.explorer === view ? null : view,
      })),

    focusGroup: (sessionId, groupId) =>
      update(sessionId, (panel) => {
        if (groupId === "secondary" && panel.split !== "vertical") return panel;
        return { ...panel, focusedGroup: groupId };
      }),

    openLauncher: (sessionId, groupId) =>
      update(sessionId, (panel) => {
        const targetGroup: GroupId =
          groupId ?? (panel.split === "vertical" ? panel.focusedGroup : "primary");
        const split: "none" | "vertical" = targetGroup === "secondary" ? "vertical" : panel.split;
        const grp = panel.groups[targetGroup];
        return {
          ...panel,
          open: true,
          split,
          focusedGroup: targetGroup,
          groups: {
            ...panel.groups,
            [targetGroup]: { ...grp, launcher: true },
          },
        };
      }),

    closeLauncher: (sessionId, groupId) =>
      update(sessionId, (panel) => {
        const targetGroup: GroupId = groupId ?? panel.focusedGroup;
        const grp = panel.groups[targetGroup];
        if (!grp.launcher) return panel;
        return {
          ...panel,
          groups: {
            ...panel.groups,
            [targetGroup]: { ...grp, launcher: false },
          },
        };
      }),

    toggleLauncher: (sessionId, groupId) =>
      update(sessionId, (panel) => {
        const targetGroup: GroupId =
          groupId ?? (panel.split === "vertical" ? panel.focusedGroup : "primary");
        const split: "none" | "vertical" = targetGroup === "secondary" ? "vertical" : panel.split;
        const grp = panel.groups[targetGroup];
        if (grp.launcher) {
          // 下分屏空组仅由 launcher 撑起，再次点 `+` 不误折叠分屏（可通过 Esc 或合并按钮关闭）。
          if (targetGroup === "secondary" && grp.tabs.length === 0) {
            return { ...panel, open: true, focusedGroup: targetGroup };
          }
          return {
            ...panel,
            open: true,
            focusedGroup: targetGroup,
            groups: {
              ...panel.groups,
              [targetGroup]: { ...grp, launcher: false },
            },
          };
        }
        return {
          ...panel,
          open: true,
          split,
          focusedGroup: targetGroup,
          groups: {
            ...panel.groups,
            [targetGroup]: { ...grp, launcher: true },
          },
        };
      }),

    openTab: (sessionId, ref, options = {}) => {
      const key = tabKey(ref);
      const activate = options.activate ?? true;
      const preview = options.preview ?? false;
      let replaced: TabRef | undefined;

      update(sessionId, (panel) => {
        const existing = findTabLocation(panel, key);
        const requestedGroup: GroupId =
          options.group ?? (panel.split === "vertical" ? panel.focusedGroup : "primary");
        const split: "none" | "vertical" =
          requestedGroup === "secondary" ? "vertical" : panel.split;

        if (existing) {
          const targetGroupId = options.group ?? existing.groupId;
          const promoted = existing.tab.preview && !preview;
          const updatedTab: PanelTab = promoted
            ? { ...existing.tab, preview: false }
            : existing.tab;

          if (targetGroupId === existing.groupId) {
            const grp = panel.groups[existing.groupId];
            const tabs = grp.tabs.map((item) => (item.key === key ? updatedTab : item));
            return {
              ...panel,
              open: true,
              split,
              focusedGroup: activate ? existing.groupId : panel.focusedGroup,
              groups: {
                ...panel.groups,
                [existing.groupId]: {
                  ...grp,
                  tabs,
                  active: activate ? key : grp.active,
                  mru: activate ? pushMru(grp.mru, key) : grp.mru,
                  launcher: activate ? false : grp.launcher,
                },
              },
            };
          }

          // 跨组迁移已有标签
          const src = panel.groups[existing.groupId];
          const dst = panel.groups[targetGroupId];
          const srcTabs = src.tabs.filter((item) => item.key !== key);
          const srcMru = src.mru.filter((item) => item !== key);
          const dstTabs = [...dst.tabs, updatedTab];
          return {
            ...panel,
            open: true,
            split: targetGroupId === "secondary" ? "vertical" : split,
            focusedGroup: activate ? targetGroupId : panel.focusedGroup,
            groups: {
              ...panel.groups,
              [existing.groupId]: {
                ...src,
                tabs: srcTabs,
                mru: srcMru,
                active: src.active === key ? (srcMru.at(-1) ?? null) : src.active,
              },
              [targetGroupId]: {
                ...dst,
                tabs: dstTabs,
                active: activate ? key : (dst.active ?? key),
                mru: activate ? pushMru(dst.mru, key) : [...dst.mru, key],
                launcher: activate ? false : dst.launcher,
              },
            },
          };
        }

        // 新建标签
        const grp = panel.groups[requestedGroup];
        const newTab = makeTab(ref, preview, false);
        const tabs = [...grp.tabs];
        let mru = [...grp.mru];

        if (preview) {
          const previewIdx = tabs.findIndex((item) => item.preview && !item.pinned);
          if (previewIdx >= 0) {
            replaced = tabs[previewIdx].ref;
            mru = mru.filter((item) => item !== tabs[previewIdx].key);
            tabs[previewIdx] = newTab;
          } else if (grp.launcher) {
            tabs.push(newTab);
          } else {
            const activeIdx = grp.active ? tabs.findIndex((item) => item.key === grp.active) : -1;
            const insertAt = activeIdx >= 0 ? activeIdx + 1 : tabs.length;
            const minUnpinned = tabs.filter((item) => item.pinned).length;
            tabs.splice(Math.max(insertAt, minUnpinned), 0, newTab);
          }
        } else if (grp.launcher) {
          // 从新建入口（+）打开实际标签时直接追到末尾，与 `+` 方位一致。
          tabs.push(newTab);
        } else {
          const activeIdx = grp.active ? tabs.findIndex((item) => item.key === grp.active) : -1;
          const insertAt = activeIdx >= 0 ? activeIdx + 1 : tabs.length;
          const minUnpinned = tabs.filter((item) => item.pinned).length;
          tabs.splice(Math.max(insertAt, minUnpinned), 0, newTab);
        }

        return {
          ...panel,
          open: true,
          split,
          focusedGroup: activate ? requestedGroup : panel.focusedGroup,
          groups: {
            ...panel.groups,
            [requestedGroup]: {
              ...grp,
              tabs,
              active: activate ? key : (grp.active ?? key),
              mru: activate ? pushMru(mru, key) : [...mru, key],
              launcher: activate ? false : grp.launcher,
            },
          },
          closed: panel.closed.filter((item) => tabKey(item) !== key),
        };
      });

      return { key, replaced };
    },

    activateTab: (sessionId, key) =>
      update(sessionId, (panel) => {
        const loc = findTabLocation(panel, key);
        if (!loc) return panel;
        const grp = panel.groups[loc.groupId];
        return {
          ...panel,
          open: true,
          focusedGroup: loc.groupId,
          groups: {
            ...panel.groups,
            [loc.groupId]: {
              ...grp,
              active: key,
              mru: pushMru(grp.mru, key),
              launcher: false,
            },
          },
        };
      }),

    promotePreview: (sessionId, key) =>
      update(sessionId, (panel) => {
        const loc = findTabLocation(panel, key);
        if (!loc?.tab.preview) return panel;
        const grp = panel.groups[loc.groupId];
        return {
          ...panel,
          groups: {
            ...panel.groups,
            [loc.groupId]: {
              ...grp,
              tabs: grp.tabs.map((item) => (item.key === key ? { ...item, preview: false } : item)),
            },
          },
        };
      }),

    togglePinTab: (sessionId, key) =>
      update(sessionId, (panel) => {
        const loc = findTabLocation(panel, key);
        if (!loc) return panel;
        const grp = panel.groups[loc.groupId];
        const nextPinned = !loc.tab.pinned;
        const rest = grp.tabs.filter((item) => item.key !== key);
        const pinnedCount = rest.filter((item) => item.pinned).length;
        const updated: PanelTab = { ...loc.tab, pinned: nextPinned, preview: false };
        // 固定插在固定区末尾；取消固定放在非固定区开头，视觉位移最小。
        rest.splice(pinnedCount, 0, updated);
        return {
          ...panel,
          groups: { ...panel.groups, [loc.groupId]: { ...grp, tabs: rest } },
        };
      }),

    closeTab: (sessionId, key) => {
      let closedRef: TabRef | null = null;
      update(sessionId, (panel) => {
        const loc = findTabLocation(panel, key);
        if (!loc) return panel;
        closedRef = loc.tab.ref;
        const grp = panel.groups[loc.groupId];
        const tabs = grp.tabs.filter((item) => item.key !== key);
        const mru = grp.mru.filter((item) => item !== key);
        const active = grp.active === key ? (mru.at(-1) ?? null) : grp.active;
        const closed = [...panel.closed.filter((item) => tabKey(item) !== key), loc.tab.ref].slice(
          -MAX_CLOSED,
        );
        return {
          ...panel,
          groups: { ...panel.groups, [loc.groupId]: { ...grp, tabs, mru, active } },
          closed,
        };
      });
      return closedRef;
    },

    replaceTabRef: (sessionId, oldKey, newRef) =>
      update(sessionId, (panel) => {
        const loc = findTabLocation(panel, oldKey);
        if (!loc) return panel;
        const newKey = tabKey(newRef);
        const grp = panel.groups[loc.groupId];
        const tabs = grp.tabs.map((item) =>
          item.key === oldKey ? { ...item, ref: newRef, key: newKey } : item,
        );
        const mru = grp.mru.map((item) => (item === oldKey ? newKey : item));
        const active = grp.active === oldKey ? newKey : grp.active;
        return {
          ...panel,
          groups: { ...panel.groups, [loc.groupId]: { ...grp, tabs, mru, active } },
        };
      }),

    reopenClosedTab: (sessionId) => {
      const panel = ensure(sessionId);
      const last = panel.closed.at(-1);
      if (!last) return null;
      get().openTab(sessionId, last, { preview: false });
      return last;
    },

    reorderTab: (sessionId, groupId, fromIndex, toIndex) =>
      update(sessionId, (panel) => {
        const grp = panel.groups[groupId];
        if (
          fromIndex === toIndex ||
          fromIndex < 0 ||
          toIndex < 0 ||
          fromIndex >= grp.tabs.length ||
          toIndex >= grp.tabs.length
        ) {
          return panel;
        }
        const tabs = [...grp.tabs];
        const [moved] = tabs.splice(fromIndex, 1);
        const targetPinned = grp.tabs[toIndex]?.pinned ?? false;
        // 拖动本身把预览标签转正；跨过固定分界时同步 pinned 状态以保证顺序自然。
        const nextTab: PanelTab = { ...moved, preview: false, pinned: targetPinned };
        tabs.splice(toIndex, 0, nextTab);
        return {
          ...panel,
          groups: { ...panel.groups, [groupId]: { ...grp, tabs } },
        };
      }),

    moveTabToGroup: (sessionId, key, targetGroup, targetIndex) =>
      update(sessionId, (panel) => {
        const loc = findTabLocation(panel, key);
        if (!loc) return panel;
        if (loc.groupId === targetGroup) {
          if (targetIndex === undefined || targetIndex === loc.index) return panel;
          const grp = panel.groups[targetGroup];
          const tabs = [...grp.tabs];
          const [moved] = tabs.splice(loc.index, 1);
          const bounded = Math.max(0, Math.min(tabs.length, targetIndex));
          tabs.splice(bounded, 0, { ...moved, preview: false });
          return { ...panel, groups: { ...panel.groups, [targetGroup]: { ...grp, tabs } } };
        }
        const src = panel.groups[loc.groupId];
        const dst = panel.groups[targetGroup];
        const srcTabs = src.tabs.filter((item) => item.key !== key);
        const srcMru = src.mru.filter((item) => item !== key);
        const dstTabs = [...dst.tabs];
        const moved: PanelTab = { ...loc.tab, preview: false, pinned: false };
        const insertAt =
          targetIndex === undefined
            ? dstTabs.length
            : Math.max(0, Math.min(dstTabs.length, targetIndex));
        dstTabs.splice(insertAt, 0, moved);
        return {
          ...panel,
          open: true,
          split: "vertical",
          focusedGroup: targetGroup,
          groups: {
            ...panel.groups,
            [loc.groupId]: {
              ...src,
              tabs: srcTabs,
              mru: srcMru,
              active: src.active === key ? (srcMru.at(-1) ?? null) : src.active,
            },
            [targetGroup]: {
              ...dst,
              tabs: dstTabs,
              active: key,
              mru: pushMru(dst.mru, key),
              launcher: false,
            },
          },
        };
      }),

    splitDown: (sessionId, moveKey) =>
      update(sessionId, (panel) => {
        if (moveKey) {
          const loc = findTabLocation(panel, moveKey);
          if (loc && loc.groupId === "primary" && panel.groups.primary.tabs.length > 1) {
            const src = panel.groups.primary;
            const dst = panel.groups.secondary;
            const srcTabs = src.tabs.filter((item) => item.key !== moveKey);
            const srcMru = src.mru.filter((item) => item !== moveKey);
            const moved: PanelTab = { ...loc.tab, preview: false, pinned: false };
            return {
              ...panel,
              open: true,
              split: "vertical",
              focusedGroup: "secondary",
              groups: {
                primary: {
                  ...src,
                  tabs: srcTabs,
                  mru: srcMru,
                  active: src.active === moveKey ? (srcMru.at(-1) ?? null) : src.active,
                },
                secondary: {
                  ...dst,
                  tabs: [...dst.tabs, moved],
                  active: moved.key,
                  mru: pushMru(dst.mru, moved.key),
                  launcher: false,
                },
              },
            };
          }
        }
        // 已分屏且未指定移动目标时，再次点击即合并。
        if (panel.split === "vertical" && !moveKey) {
          const primary = panel.groups.primary;
          const secondary = panel.groups.secondary;
          const mergedTabs = [...primary.tabs, ...secondary.tabs];
          return {
            ...panel,
            split: "none",
            focusedGroup: "primary",
            groups: {
              primary: {
                ...primary,
                tabs: mergedTabs,
                mru: [...primary.mru, ...secondary.mru],
                active: primary.active ?? secondary.active,
                launcher: mergedTabs.length === 0 ? primary.launcher || secondary.launcher : false,
              },
              secondary: emptyGroup("secondary"),
            },
          };
        }
        // 尚无第二组标签：在第二组直接进入 launcher 态，不在标签条里塞占位标签。
        const primary =
          panel.groups.primary.tabs.length > 0 || panel.groups.primary.launcher
            ? panel.groups.primary
            : {
                id: "primary" as const,
                tabs: [makeTab({ kind: "changes" }, false)],
                active: "changes",
                mru: ["changes"],
                launcher: false,
              };
        const nextSecondary =
          panel.groups.secondary.tabs.length > 0
            ? panel.groups.secondary
            : { ...emptyGroup("secondary"), launcher: true };
        return {
          ...panel,
          open: true,
          split: "vertical",
          focusedGroup: "secondary",
          groups: {
            primary,
            secondary: nextSecondary,
          },
        };
      }),

    mergeSplit: (sessionId) =>
      update(sessionId, (panel) => {
        if (panel.split !== "vertical") return panel;
        const primary = panel.groups.primary;
        const secondary = panel.groups.secondary;
        const mergedTabs = [...primary.tabs, ...secondary.tabs];
        return {
          ...panel,
          split: "none",
          focusedGroup: "primary",
          groups: {
            primary: {
              ...primary,
              tabs: mergedTabs,
              mru: [...primary.mru, ...secondary.mru],
              active:
                panel.focusedGroup === "secondary"
                  ? (secondary.active ?? primary.active)
                  : (primary.active ?? secondary.active),
              launcher: mergedTabs.length === 0 ? primary.launcher || secondary.launcher : false,
            },
            secondary: emptyGroup("secondary"),
          },
        };
      }),

    setSplitRatio: (sessionId, ratio) =>
      update(sessionId, (panel) => ({ ...panel, splitRatio: clampRatio(ratio) })),

    cycleTab: (sessionId, delta) =>
      update(sessionId, (panel) => {
        const grp = panel.groups[panel.focusedGroup];
        if (grp.tabs.length === 0) return panel;
        if (grp.launcher) {
          const nextKey = grp.active ?? grp.tabs[0].key;
          return {
            ...panel,
            open: true,
            groups: {
              ...panel.groups,
              [panel.focusedGroup]: {
                ...grp,
                active: nextKey,
                mru: pushMru(grp.mru, nextKey),
                launcher: false,
              },
            },
          };
        }
        if (grp.tabs.length <= 1) return panel;
        const current = grp.active ? grp.tabs.findIndex((item) => item.key === grp.active) : 0;
        const nextIdx = (current + delta + grp.tabs.length) % grp.tabs.length;
        const nextKey = grp.tabs[nextIdx].key;
        return {
          ...panel,
          open: true,
          groups: {
            ...panel.groups,
            [panel.focusedGroup]: {
              ...grp,
              active: nextKey,
              mru: pushMru(grp.mru, nextKey),
              launcher: false,
            },
          },
        };
      }),

    activateTabByIndex: (sessionId, index) =>
      update(sessionId, (panel) => {
        const grp = panel.groups[panel.focusedGroup];
        const target = grp.tabs[index];
        if (!target) return panel;
        return {
          ...panel,
          open: true,
          groups: {
            ...panel.groups,
            [panel.focusedGroup]: {
              ...grp,
              active: target.key,
              mru: pushMru(grp.mru, target.key),
              launcher: false,
            },
          },
        };
      }),

    remapFilePaths: (remap, worktreeSessionId) => {
      // 文件改名会改变所有引用；切换工作树时历史 diff 仍属于原路径。
      const mapRef = (ref: TabRef) =>
        worktreeSessionId && ref.kind === "diff" ? ref : remapRef(ref, remap);
      const current = get().bySession;
      let changed = false;
      const nextBySession: Record<string, SessionPanel> = {};
      for (const [id, panel] of Object.entries(current)) {
        if (worktreeSessionId && id !== worktreeSessionId) {
          nextBySession[id] = panel;
          continue;
        }
        let sessionChanged = false;
        const remapGroup = (grp: PanelGroup): PanelGroup => {
          const keyMap = new Map<string, string>();
          const tabs = grp.tabs.map((item) => {
            const nextRef = mapRef(item.ref);
            if (nextRef === item.ref) return item;
            sessionChanged = true;
            const nextKey = tabKey(nextRef);
            keyMap.set(item.key, nextKey);
            return { ...item, ref: nextRef, key: nextKey };
          });
          if (keyMap.size === 0) return grp;
          return {
            ...grp,
            tabs,
            active: grp.active ? (keyMap.get(grp.active) ?? grp.active) : null,
            mru: grp.mru.map((k) => keyMap.get(k) ?? k),
          };
        };
        const primary = remapGroup(panel.groups.primary);
        const secondary = remapGroup(panel.groups.secondary);
        const closed = panel.closed.map((ref) => {
          const next = mapRef(ref);
          if (next !== ref) sessionChanged = true;
          return next;
        });
        if (sessionChanged) {
          changed = true;
          nextBySession[id] = normalizePanel({
            ...panel,
            groups: { primary, secondary },
            closed,
          });
        } else {
          nextBySession[id] = panel;
        }
      }
      if (!changed) return;
      set({ bySession: nextBySession });
      savePersisted(nextBySession);
    },

    focusSwarmPost: (sessionId, seq, swarmId) => {
      get().openTab(sessionId, { kind: "swarm" }, { preview: false });
      swarmFocusNonce += 1;
      set((state) => ({
        swarmFocus: {
          ...state.swarmFocus,
          [sessionId]: { swarmId, seq, nonce: swarmFocusNonce },
        },
      }));
    },

    clearSwarmFocus: (sessionId) => {
      const { swarmFocus } = get();
      if (!(sessionId in swarmFocus)) return;
      const { [sessionId]: _removed, ...rest } = swarmFocus;
      set({ swarmFocus: rest });
    },

    migrateDraft: (newSessionId) => {
      const { bySession } = get();
      const draft = bySession["draft-session"];
      if (!draft) return;
      const { "draft-session": _dropped, ...rest } = bySession;
      const next = { ...rest, [newSessionId]: draft };
      set({ bySession: next, legacyConsumed: true });
      savePersisted(next);
    },

    dropSession: (sessionId) => {
      const { bySession, swarmFocus } = get();
      const hasPanel = sessionId in bySession;
      const hasFocus = sessionId in swarmFocus;
      if (!hasPanel && !hasFocus) return;
      const { [sessionId]: _removed, ...rest } = bySession;
      const { [sessionId]: _removedFocus, ...restFocus } = swarmFocus;
      set({ bySession: rest, swarmFocus: restFocus });
      if (hasPanel) savePersisted(rest);
    },
  };
});
