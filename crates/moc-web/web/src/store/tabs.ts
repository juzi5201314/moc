// 每个页面独立维护打开的会话；跨页面只共享下次启动的目标，不保存历史标签列表。

import { create } from "zustand";
import { routeOf } from "@/lib/route";

const LAST_SESSION_KEY = "moc-web-last-session";
const LEGACY_TABS_KEY = "moc-web-tabs";
const DRAFT = "draft-session";
const UPDATE_SESSION_KEY = "moc-web-update-session";

/** 更新会同时刷新多个页面，每页的活动会话只交给本页的下一次加载。 */
export function rememberUpdateSession() {
  sessionStorage.setItem(UPDATE_SESSION_KEY, useTabs.getState().active ?? DRAFT);
}

function takeUpdateSession() {
  try {
    const id = sessionStorage.getItem(UPDATE_SESSION_KEY);
    if (id) sessionStorage.removeItem(UPDATE_SESSION_KEY);
    return id;
  } catch {
    return null;
  }
}

function lastSession(): string | null {
  try {
    const saved = localStorage.getItem(LAST_SESSION_KEY);
    if (saved !== null) return saved || null;

    // 旧版的 open 是打开顺序，不是最近访问顺序。只迁移明确的选择，隔离仍在写旧键的页面。
    const raw = localStorage.getItem(LEGACY_TABS_KEY);
    if (!raw) return null;
    const { active, open }: { active?: unknown; open?: unknown } = JSON.parse(raw);
    const id =
      typeof active === "string" && Array.isArray(open) && open.includes(active) ? active : DRAFT;
    localStorage.setItem(LAST_SESSION_KEY, id);
    return id;
  } catch {
    return null;
  }
}

function loadTabs(id = lastSession()) {
  return id && id !== DRAFT ? { open: [id], active: id } : { open: [], active: null };
}

export type TabsState = {
  open: string[];
  active: string | null;
  finishRestore: () => void;
  add: (id: string, activate?: boolean) => void;
  close: (id: string) => void;
  activate: (id: string) => void;
  replace: (oldId: string, newId: string) => void;
  move: (from: number, to: number) => void;
};

export const useTabs = create<TabsState>()((set, get) => {
  const previous = takeUpdateSession();
  const initial = loadTabs(previous ?? lastSession());
  let restoring = !previous && initial.active !== null;
  const select = (id: string) => {
    restoring = false;
    localStorage.setItem(LAST_SESSION_KEY, id);
  };
  return {
    ...initial,
    finishRestore: () => {
      // 首次握手期间其他页面可能更新选择；当前页已主动切换或断线重连时不再跟随。
      if (!restoring) return;
      restoring = false;
      set(loadTabs());
    },
    add: (id, activate = true) => {
      const { open, active } = get();
      if (activate) select(id);
      set({
        open: open.includes(id) ? open : [...open, id],
        active: activate ? id : (active ?? id),
      });
    },
    close: (id) => {
      const { open, active } = get();
      const index = open.indexOf(id);
      if (index < 0) return;
      const next = open.filter((item) => item !== id);
      const nextActive = active === id ? (next[Math.min(index, next.length - 1)] ?? null) : active;
      if (active === id && id !== DRAFT && lastSession() === id) select(nextActive ?? DRAFT);
      set({ open: next, active: nextActive });
    },
    activate: (id) => {
      if (!get().open.includes(id)) return;
      select(id);
      set({ active: id });
    },
    replace: (oldId, newId) => {
      const { open, active } = get();
      const replaced = open.map((item) => (item === oldId ? newId : item));
      const deduped = replaced.filter((item, index) => replaced.indexOf(item) === index);
      if (active === oldId && lastSession() === oldId) select(newId);
      set({ open: deduped, active: active === oldId ? newId : active });
    },
    move: (from, to) => {
      const open = [...get().open];
      const [item] = open.splice(from, 1);
      if (item === undefined) return;
      open.splice(to, 0, item);
      set({ open });
    },
  };
});

export function isViewingSession(sessionId: string): boolean {
  return (
    useTabs.getState().active === sessionId &&
    (typeof window === "undefined" || routeOf(window.location.pathname) === "agent")
  );
}
