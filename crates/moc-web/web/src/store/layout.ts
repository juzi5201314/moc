// 窗口级布局尺寸、工作区展开状态与文件树显示偏好，持久化到 localStorage。
// 右侧检查面板的开关、标签与分屏已按会话迁入 store/panel.ts。

import { create } from "zustand";

export const SIDEBAR_MIN = 232;
export const SIDEBAR_MAX = 400;
export const SIDEBAR_DEFAULT = 300;
/** 窗口窄于此值时侧栏改为浮层，主舞台不被挤压。 */
export const NARROW_VIEWPORT = 1080;
/** 手机宽度阈值（与 Tailwind `md:` 对齐）：小于此值时隐藏常驻 AppRail，释放完整主舞台宽度。 */
export const MOBILE_VIEWPORT = 768;

export const RIGHTBAR_MIN = 360;
export const RIGHTBAR_DEFAULT = 560;
export const RIGHTBAR_MAX_RATIO = 0.7;
const LEGACY_RIGHTBAR_DEFAULT = 480;
const RAIL_WIDTH = 52;
const MAIN_MIN_WIDTH = 440;
const FILES_TREE_MIN = 216;
const FILES_TREE_MAX = 380;
const FILES_TREE_DEFAULT = 248;

type LegacyInspectorTab = "files" | "terminal" | "changes" | "btw" | "launcher";

type Persisted = {
  sidebarCollapsed: boolean;
  sidebarWidth: number;
  /** 按完整目录路径记住展开的工作区；未记录的默认收起。 */
  expandedWorkspaces: Record<string, true>;
  rightbarWidth: number;
  /** 文件树显示隐藏文件开关。 */
  filesShowHidden: boolean;
  /** Explorer 宽屏并排模式下的树宽（px）。 */
  filesTreeWidth: number;
};

const STORAGE_KEY = "moc-web-layout-v5";
const V4_STORAGE_KEY = "moc-web-layout-v4";
const RAIL_STORAGE_KEY = "moc-web-layout-v3";
const LEGACY_STORAGE_KEY = "moc-web-layout-v2";
const LEGACY_RAIL_WIDTH = 46;

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, Math.round(value)));
}

/** 右栏宽度上限：扣除左侧标签轨与可见会话栏后，再给主舞台保底留出舒适阅读宽。 */
function rightbarMax(): number {
  const { sidebarCollapsed, sidebarWidth } = useLayout.getState();
  const occupied = RAIL_WIDTH + (sidebarCollapsed ? 0 : sidebarWidth) + 12;
  return Math.max(
    RIGHTBAR_MIN,
    Math.min(window.innerWidth * RIGHTBAR_MAX_RATIO, window.innerWidth - occupied - MAIN_MIN_WIDTH),
  );
}

let legacyInspectorTabCache: LegacyInspectorTab | null = null;

/** 供 panel store 首次迁移旧布局的 inspectorTab 偏好（只读，不影响新写入）。 */
export function readLegacyInspectorTab(): LegacyInspectorTab | null {
  return legacyInspectorTabCache;
}

function load(): Persisted {
  const fallback: Persisted = {
    sidebarCollapsed: false,
    sidebarWidth: SIDEBAR_DEFAULT,
    expandedWorkspaces: {},
    rightbarWidth: RIGHTBAR_DEFAULT,
    filesShowHidden: false,
    filesTreeWidth: FILES_TREE_DEFAULT,
  };
  try {
    const saved = localStorage.getItem(STORAGE_KEY);
    const fromV4 = saved === null ? localStorage.getItem(V4_STORAGE_KEY) : null;
    const withRail =
      saved === null && fromV4 === null ? localStorage.getItem(RAIL_STORAGE_KEY) : null;
    const legacy =
      saved === null && fromV4 === null && withRail === null
        ? localStorage.getItem(LEGACY_STORAGE_KEY)
        : null;
    const parsed: unknown = JSON.parse(saved ?? fromV4 ?? withRail ?? legacy ?? "null");
    if (!parsed || typeof parsed !== "object") return fallback;
    const raw = parsed as Partial<Persisted> & { inspectorTab?: unknown };
    if (
      raw.inspectorTab === "files" ||
      raw.inspectorTab === "terminal" ||
      raw.inspectorTab === "changes" ||
      raw.inspectorTab === "btw" ||
      raw.inspectorTab === "launcher"
    ) {
      legacyInspectorTabCache = raw.inspectorTab;
    }
    // 从旧布局迁移时，若右侧栏仍停在旧默认 480px，则升级为更舒展的新默认宽度；手动拖宽/拖窄过则尊重原值。
    const rawRightbar =
      typeof raw.rightbarWidth === "number" && Number.isFinite(raw.rightbarWidth)
        ? saved === null && raw.rightbarWidth === LEGACY_RIGHTBAR_DEFAULT
          ? RIGHTBAR_DEFAULT
          : raw.rightbarWidth
        : RIGHTBAR_DEFAULT;
    return {
      sidebarCollapsed: Boolean(raw.sidebarCollapsed),
      sidebarWidth: clamp(
        typeof raw.sidebarWidth === "number"
          ? raw.sidebarWidth - (withRail === null ? 0 : LEGACY_RAIL_WIDTH)
          : SIDEBAR_DEFAULT,
        SIDEBAR_MIN,
        SIDEBAR_MAX,
      ),
      expandedWorkspaces: Object.fromEntries(
        Object.entries(raw.expandedWorkspaces ?? {}).filter(([, expanded]) => expanded === true),
      ),
      rightbarWidth: Math.max(RIGHTBAR_MIN, rawRightbar),
      filesShowHidden: Boolean(raw.filesShowHidden),
      filesTreeWidth: clamp(
        raw.filesTreeWidth ?? FILES_TREE_DEFAULT,
        FILES_TREE_MIN,
        FILES_TREE_MAX,
      ),
    };
  } catch {
    return fallback;
  }
}

export type LayoutState = Persisted & {
  /** 窄窗口下侧栏以浮层展开（不持久化）。 */
  sidebarOverlay: boolean;
  toggleSidebar: () => void;
  setSidebarOverlay: (open: boolean) => void;
  setSidebarWidth: (width: number) => void;
  toggleWorkspace: (cwd: string) => void;
  setRightbarWidth: (width: number) => void;
  setFilesShowHidden: (show: boolean) => void;
  setFilesTreeWidth: (width: number) => void;
};

export const useLayout = create<LayoutState>()((set, get) => {
  const persist = () => {
    const {
      sidebarCollapsed,
      sidebarWidth,
      expandedWorkspaces,
      rightbarWidth,
      filesShowHidden,
      filesTreeWidth,
    } = get();
    try {
      localStorage.setItem(
        STORAGE_KEY,
        JSON.stringify({
          sidebarCollapsed,
          sidebarWidth,
          expandedWorkspaces,
          rightbarWidth,
          filesShowHidden,
          filesTreeWidth,
        }),
      );
    } catch {
      // 隐私模式等写不进去时只影响下次打开的布局
    }
  };
  return {
    ...load(),
    sidebarOverlay: false,
    toggleSidebar: () => {
      if (window.innerWidth < NARROW_VIEWPORT) {
        set((state) => ({ sidebarOverlay: !state.sidebarOverlay }));
        return;
      }
      set((state) => ({ sidebarCollapsed: !state.sidebarCollapsed }));
      persist();
    },
    setSidebarOverlay: (open) => set({ sidebarOverlay: open }),
    setSidebarWidth: (width) => {
      set({ sidebarWidth: clamp(width, SIDEBAR_MIN, SIDEBAR_MAX) });
      persist();
    },
    toggleWorkspace: (cwd) => {
      const expandedWorkspaces = { ...get().expandedWorkspaces };
      if (expandedWorkspaces[cwd]) delete expandedWorkspaces[cwd];
      else expandedWorkspaces[cwd] = true;
      set({ expandedWorkspaces });
      persist();
    },
    setRightbarWidth: (width) => {
      set({ rightbarWidth: clamp(width, RIGHTBAR_MIN, rightbarMax()) });
      persist();
    },
    setFilesShowHidden: (show) => {
      set({ filesShowHidden: show });
      persist();
    },
    setFilesTreeWidth: (width) => {
      set({ filesTreeWidth: clamp(width, FILES_TREE_MIN, FILES_TREE_MAX) });
      persist();
    },
  };
});
