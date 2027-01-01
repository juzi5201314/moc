// 设置弹窗：左侧分类导航（带 motion 滑块）+ 顶部范围切换与路径胶囊 + 右侧分区内容；
// 改动即时乐观保存，顶栏动态呈现 Saving / Saved 状态；全局搜索同时覆盖 App 偏好与 Core 配置。

import {
  CheckIcon,
  CommandIcon,
  CopyIcon,
  CpuIcon,
  DollarSignIcon,
  FileTextIcon,
  GitForkIcon,
  GlobeIcon,
  HardDriveIcon,
  ImageIcon,
  LayersIcon,
  LayoutGridIcon,
  Loader2Icon,
  NetworkIcon,
  PlugIcon,
  PuzzleIcon,
  SearchIcon,
  ServerIcon,
  Settings2Icon,
  ShieldIcon,
  SlidersHorizontalIcon,
  SparklesIcon,
  WaypointsIcon,
  WrenchIcon,
  XIcon,
} from "lucide-react";
import { AnimatePresence, motion, useReducedMotion } from "motion/react";
import {
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import { EASE_OUT_EXPO, EASE_STANDARD } from "@/components/common/motion";
import { DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { type MsgKey, useT } from "@/lib/i18n";
import { useMobile, useTouchInput } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import type { ConfigField, ConfigScope, SettingsDocument } from "@/protocol/types";
import { type SettingsSection, useUi } from "@/store/ui";
import { FieldList } from "./field";
import { PricingCatalogSection } from "./pricing-section";
import {
  GeneralSection,
  isPricingField,
  isRoleField,
  PluginsOverview,
  RolesSection,
  ShortcutsSection,
  SwarmSection,
} from "./sections";
import { SegmentedControl } from "./settings-controls";
import { SettingsContent, SettingsLoading, settingsModule } from "./settings-loading";
import { flushSettings, useActiveSettings, useSettings } from "./settings-store";

const providers = settingsModule(() => import("./providers").then((m) => m.ProvidersSection));
const browser = settingsModule(() => import("./browser-section").then((m) => m.BrowserSection));
const sandbox = settingsModule(() => import("./sandbox-section").then((m) => m.SandboxSection));
const worktrees = settingsModule(() => import("./worktree-section").then((m) => m.WorktreeSection));
const storage = settingsModule(() => import("./storage/manager").then((m) => m.StorageManager));
const imagePlayground = settingsModule(() =>
  import("@/components/image-playground/playground-settings").then(
    (m) => m.ImagePlaygroundSettingsSection,
  ),
);

type SectionMeta = {
  id: SettingsSection;
  label: MsgKey;
  description?: MsgKey;
  icon: ReactNode;
  /** 只读 core 配置的分区；`fields` 选出本分区展示的字段。 */
  fields?: (field: ConfigField) => boolean;
};

// `field.tab` 是本地化文本不能比较；按 path 前缀分派（与 TUI 同规则）。
const byPath =
  (...roots: string[]) =>
  (field: ConfigField) =>
    roots.includes(field.path[0]);

const NAV: { group: MsgKey; items: SectionMeta[] }[] = [
  {
    group: "sd.group_app",
    items: [
      {
        id: "general",
        label: "sd.general",
        icon: <Settings2Icon />,
        fields: byPath("general"),
      },
      {
        id: "network",
        label: "sd.network",
        description: "sd.network_desc",
        icon: <WaypointsIcon />,
        fields: byPath("network"),
      },
      {
        id: "shortcuts",
        label: "sd.shortcuts",
        description: "sd.shortcuts_desc",
        icon: <CommandIcon />,
      },
      {
        id: "image_playground",
        label: "sd.image_playground",
        description: "sd.image_playground_desc",
        icon: <ImageIcon />,
      },
    ],
  },
  {
    group: "sd.group_models",
    items: [
      {
        id: "providers",
        label: "sd.providers",
        description: "sd.providers_desc",
        icon: <ServerIcon />,
        fields: byPath("providers", "defaults"),
      },
      {
        id: "roles",
        label: "sd.roles",
        description: "sd.roles_desc",
        icon: <SparklesIcon />,
        fields: isRoleField,
      },
      {
        id: "pricing",
        label: "sd.pricing",
        description: "sd.pricing_desc",
        icon: <DollarSignIcon />,
        fields: isPricingField,
      },
      {
        id: "swarm",
        label: "sd.swarm",
        description: "sw.settings_desc",
        icon: <NetworkIcon />,
        fields: byPath("swarm"),
      },
    ],
  },
  {
    group: "sd.group_agent",
    items: [
      {
        id: "instructions",
        label: "sd.instructions",
        description: "sd.instructions_desc",
        icon: <FileTextIcon />,
        fields: byPath("context_files", "system_prompt", "git"),
      },
      {
        id: "skills",
        label: "sd.skills",
        description: "sd.skills_desc",
        icon: <LayersIcon />,
        fields: byPath("skills"),
      },
      {
        id: "tools",
        label: "sd.tools",
        description: "sd.tools_desc",
        icon: <WrenchIcon />,
        fields: (field) =>
          (field.path[0] === "tools" && field.path[1] !== "browser") ||
          field.path[0] === "web_fetch",
      },
      {
        id: "browser",
        label: "sd.browser",
        description: "sd.browser_desc",
        icon: <GlobeIcon />,
        fields: (field) => field.path[0] === "tools" && field.path[1] === "browser",
      },
      {
        id: "sandbox",
        label: "sd.sandbox",
        description: "sd.sandbox_desc",
        icon: <ShieldIcon />,
        fields: byPath("sandbox"),
      },
      {
        id: "worktrees",
        label: "sd.worktrees",
        description: "sd.worktrees_desc",
        icon: <GitForkIcon />,
        fields: byPath("worktree"),
      },
      {
        id: "context",
        label: "sd.context",
        description: "sd.context_desc",
        icon: <CpuIcon />,
        fields: byPath("compaction", "limits"),
      },
    ],
  },
  {
    group: "sd.group_ext",
    items: [
      {
        id: "mcp",
        label: "sd.mcp",
        description: "sd.mcp_desc",
        icon: <PlugIcon />,
        fields: byPath("mcp"),
      },
      {
        id: "plugins",
        label: "sd.plugins",
        description: "sd.plugins_desc",
        icon: <PuzzleIcon />,
        fields: (field) => field.path[0] === "plugins",
      },
      {
        id: "session",
        label: "sd.session",
        description: "sd.session_desc",
        icon: <HardDriveIcon />,
        fields: byPath("session", "plan", "boost", "turbo"),
      },
      {
        id: "advanced",
        label: "sd.advanced",
        description: "sd.advanced_desc",
        icon: <SlidersHorizontalIcon />,
        fields: (field) =>
          field.advanced &&
          field.path[0] !== "plugins" &&
          field.path[0] !== "providers" &&
          field.path[0] !== "defaults",
      },
    ],
  },
];

const SECTIONS = NAV.flatMap((group) => group.items);
const LOCAL_SECTIONS: Partial<Record<SettingsSection, true>> = {
  general: true,
  shortcuts: true,
  image_playground: true,
};

/** 本地 App 设置搜索索引：让搜索 "thinking" / "font" / "theme" / "webp" 也能命中 General 与 Image Playground。 */
const LOCAL_SEARCH_ITEMS: readonly {
  section: SettingsSection;
  labelKey: MsgKey;
  descKey: MsgKey;
  keywords: string;
}[] = [
  {
    section: "network",
    labelKey: "sd.network",
    descKey: "sd.network_desc",
    keywords: "proxy no_proxy http https socks5 socks5h wsl 系统代理 直连 网络",
  },
  {
    section: "general",
    labelKey: "ss.theme",
    descKey: "ss.theme_desc",
    keywords: "theme dark light system 主题 深色 浅色",
  },
  {
    section: "general",
    labelKey: "ss.language",
    descKey: "ss.language_desc",
    keywords: "language locale zh en 语言 中文 英文",
  },
  {
    section: "general",
    labelKey: "ss.font",
    descKey: "ss.font_desc",
    keywords: "font family noto serif 字体",
  },
  {
    section: "general",
    labelKey: "ss.code_font",
    descKey: "ss.code_font_desc",
    keywords: "code font mono 等宽 代码字体",
  },
  {
    section: "general",
    labelKey: "ss.font_size",
    descKey: "ss.font_size_desc",
    keywords: "font size zoom 字号",
  },
  {
    section: "general",
    labelKey: "ss.code_font_size",
    descKey: "ss.code_font_size_desc",
    keywords: "code font size 代码字号",
  },
  {
    section: "general",
    labelKey: "ss.chat_width",
    descKey: "ss.chat_width_desc",
    keywords: "chat width standard wide full 列宽",
  },
  {
    section: "general",
    labelKey: "ss.thinking",
    descKey: "ss.thinking_desc",
    keywords: "thinking detail reasoning hidden brief full 思考 折叠",
  },
  {
    section: "general",
    labelKey: "ss.tool_display",
    descKey: "ss.tool_display_desc",
    keywords: "tool detail hidden brief 工具 展开",
  },
  {
    section: "general",
    labelKey: "ss.work_collapse",
    descKey: "ss.work_collapse_desc",
    keywords: "worked workflow collapse expand previous turns 工作流 折叠 展开 最新一轮",
  },
  {
    section: "general",
    labelKey: "ss.widgets",
    descKey: "ss.widgets_desc",
    keywords: "interactive widgets html 组件",
  },
  {
    section: "general",
    labelKey: "ss.sketches",
    descKey: "ss.sketches_desc",
    keywords: "vector sketches diagram 画板 矢量",
  },
  {
    section: "general",
    labelKey: "ss.sketch_style",
    descKey: "ss.sketch_style_desc",
    keywords: "sketch style hand clean blueprint 画板风格",
  },
  {
    section: "general",
    labelKey: "ss.visual_boost",
    descKey: "ss.visual_boost_desc",
    keywords:
      "visual boost preference mermaid sketch widget diagram 可视化 内容 倾向 增强 图表 画板",
  },
  {
    section: "general",
    labelKey: "ss.context_indicator",
    descKey: "ss.context_indicator_desc",
    keywords: "context ring indicator usage pie zones level percent 上下文 圆环 指示器",
  },
  {
    section: "general",
    labelKey: "ss.running_enter",
    descKey: "ss.running_enter_desc",
    keywords: "steer interrupt enter running 发送 中断 补充",
  },
  {
    section: "general",
    labelKey: "ss.queue_on_enter",
    descKey: "ss.queue_on_enter_desc",
    keywords: "queue enter 排队",
  },
  {
    section: "general",
    labelKey: "ss.input_history",
    descKey: "ss.history_desc",
    keywords: "history_scope workspace global clear 输入历史 工作区 全局 清除 方向键",
  },
  {
    section: "general",
    labelKey: "ss.auto_sort_workspaces",
    descKey: "ss.auto_sort_workspaces_desc",
    keywords: "sidebar workspace order activity 会话栏 侧栏 工作区 自动排序 最近活动",
  },
  {
    section: "general",
    labelKey: "ss.notify",
    descKey: "ss.notify_desc",
    keywords: "desktop notification alert 桌面通知",
  },
  {
    section: "shortcuts",
    labelKey: "sd.shortcuts",
    descKey: "sd.shortcuts_desc",
    keywords: "keybindings shortcuts hotkey 快捷键 按键",
  },
  {
    section: "image_playground",
    labelKey: "ip.set_storage_dir",
    descKey: "ip.set_storage_dir_desc",
    keywords: "image storage dir folder 图片 目录",
  },
  {
    section: "image_playground",
    labelKey: "ip.set_static_format",
    descKey: "ip.set_static_format_desc",
    keywords: "webp avif jpeg png compression 图片 压缩 格式",
  },
  {
    section: "image_playground",
    labelKey: "ip.set_edit_encoding",
    descKey: "ip.set_edit_encoding_desc",
    keywords: "multipart json edit encoding 图片 编辑 编码",
  },
];

export function SaveStatus({ compact = false }: { compact?: boolean }) {
  const t = useT();
  const saving = useSettings((state) => state.saving);
  const savedAt = useSettings((state) => state.savedAt);
  const [recent, setRecent] = useState(false);
  useEffect(() => {
    if (!savedAt) return;
    setRecent(true);
    const timer = window.setTimeout(() => setRecent(false), 1800);
    return () => window.clearTimeout(timer);
  }, [savedAt]);
  // 桌面端固定槽宽避免保存态显隐时把右侧范围切换按钮挤得左右跳动；窄屏空闲时折叠避免留白。
  const statusKey = saving > 0 ? "saving" : recent ? "saved" : null;
  return (
    <span
      className={cn(
        "inline-flex shrink-0 items-center justify-end gap-1 text-xs",
        !compact && "lg:min-w-[60px]",
        statusKey === null && (compact ? "hidden" : "hidden lg:inline-flex"),
      )}
    >
      <AnimatePresence mode="wait" initial={false}>
        {statusKey === "saving" ? (
          <motion.span
            key="saving"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1, transition: { duration: 0.14, ease: EASE_OUT_EXPO } }}
            exit={{ opacity: 0, transition: { duration: 0.12, ease: EASE_STANDARD } }}
            className="flex items-center gap-1.5 text-text-tertiary"
          >
            <Loader2Icon className="size-3.5 animate-spin" />
            {t("sd.saving")}
          </motion.span>
        ) : statusKey === "saved" ? (
          <motion.span
            key="saved"
            initial={{ opacity: 0, y: 2 }}
            animate={{ opacity: 1, y: 0, transition: { duration: 0.16, ease: EASE_OUT_EXPO } }}
            exit={{ opacity: 0, transition: { duration: 0.14, ease: EASE_STANDARD } }}
            className="flex items-center gap-1 text-success"
          >
            <CheckIcon className="size-3.5" />
            {t("sd.saved")}
          </motion.span>
        ) : null}
      </AnimatePresence>
    </span>
  );
}

/**
 * 移动端设置分类横向导航管理：
 * 1. 两端被裁切时提供动态边缘渐隐与底部进度条指示；
 * 2. 打开设置或切换分类时自动将当前选中项平滑居中到可视区；
 * 3. 保留原生触屏惯性横滑，同时为鼠标滚轮与鼠标拖拽补充横向滚动。
 */
function useSettingsNavScroll(activeSection: SettingsSection | null, open: boolean) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const itemElsRef = useRef<Map<SettingsSection, HTMLButtonElement>>(new Map());
  const activeRef = useRef<SettingsSection | null>(activeSection);
  activeRef.current = activeSection;
  const suppressClickRef = useRef(false);
  const mountedRef = useRef(false);

  const [fade, setFade] = useState({ start: false, end: false });
  const [thumb, setThumb] = useState({ visible: false, widthPct: 100, leftPct: 0 });

  const registerItem = useCallback((id: SettingsSection, node: HTMLButtonElement | null) => {
    if (node) itemElsRef.current.set(id, node);
    else itemElsRef.current.delete(id);
  }, []);

  const updateScrollState = useCallback(() => {
    const node = scrollRef.current;
    if (!node) return;
    const maxScroll = Math.max(0, node.scrollWidth - node.clientWidth);
    const overflowing = maxScroll > 2 && node.clientWidth > 0;
    const start = overflowing && node.scrollLeft > 1;
    const end = overflowing && node.scrollLeft < maxScroll - 1;
    setFade((prev) => (prev.start === start && prev.end === end ? prev : { start, end }));
    if (!overflowing) {
      setThumb((prev) => (!prev.visible ? prev : { visible: false, widthPct: 100, leftPct: 0 }));
      return;
    }
    const widthPct = Math.max(12, Math.min(100, (node.clientWidth / node.scrollWidth) * 100));
    const leftPct = (node.scrollLeft / maxScroll) * (100 - widthPct);
    setThumb((prev) =>
      prev.visible &&
      Math.abs(prev.widthPct - widthPct) < 0.25 &&
      Math.abs(prev.leftPct - leftPct) < 0.25
        ? prev
        : { visible: true, widthPct, leftPct },
    );
  }, []);

  const centerActive = useCallback((smooth: boolean, targetKey?: SettingsSection | null) => {
    const container = scrollRef.current;
    const key = targetKey ?? activeRef.current;
    if (!container || !key) return;
    const tabEl = itemElsRef.current.get(key);
    if (!tabEl) return;
    const maxScroll = Math.max(0, container.scrollWidth - container.clientWidth);
    if (maxScroll <= 1) return;
    const containerRect = container.getBoundingClientRect();
    const tabRect = tabEl.getBoundingClientRect();
    const tabCenter =
      container.scrollLeft + (tabRect.left - containerRect.left) + tabRect.width / 2;
    const target = Math.max(0, Math.min(maxScroll, tabCenter - container.clientWidth / 2));
    if (Math.abs(container.scrollLeft - target) < 0.5) return;
    const reduced =
      typeof window !== "undefined" &&
      window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
    if (smooth && !reduced && typeof container.scrollTo === "function") {
      container.scrollTo({ left: target, behavior: "smooth" });
    } else {
      container.scrollLeft = target;
    }
  }, []);

  useEffect(() => {
    const container = scrollRef.current;
    const content = contentRef.current;
    if (!container) return;

    let prevClientWidth = container.clientWidth;
    let dragActive = false;
    let dragMoved = false;
    let dragStartX = 0;
    let dragStartLeft = 0;

    const onResize = () => {
      const nextWidth = container.clientWidth;
      const widthChanged = Math.abs(nextWidth - prevClientWidth) >= 0.5;
      prevClientWidth = nextWidth;
      if (widthChanged) centerActive(false);
      updateScrollState();
    };

    const onWheel = (event: WheelEvent) => {
      if (event.ctrlKey) return;
      if (container.scrollWidth <= container.clientWidth + 1) return;
      const delta = Math.abs(event.deltaX) >= Math.abs(event.deltaY) ? event.deltaX : event.deltaY;
      if (delta === 0) return;
      const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? container.clientWidth : 1;
      event.preventDefault();
      container.scrollLeft += delta * unit;
      updateScrollState();
    };

    // 仅针对鼠标提供按住横拖，触屏完全交由浏览器原生惯性滚动处理，避免破坏手势手感。
    const onPointerDown = (event: PointerEvent) => {
      if (event.pointerType !== "mouse" || event.button !== 0) return;
      if (container.scrollWidth <= container.clientWidth + 1) return;
      dragActive = true;
      dragMoved = false;
      dragStartX = event.clientX;
      dragStartLeft = container.scrollLeft;
    };

    const onPointerMove = (event: PointerEvent) => {
      if (!dragActive) return;
      const dx = event.clientX - dragStartX;
      if (!dragMoved && Math.abs(dx) < 5) return;
      dragMoved = true;
      container.scrollLeft = dragStartLeft - dx;
      updateScrollState();
    };

    const onPointerEnd = () => {
      if (!dragActive) return;
      dragActive = false;
      if (dragMoved) {
        suppressClickRef.current = true;
        window.setTimeout(() => {
          suppressClickRef.current = false;
        }, 0);
      }
    };

    const onClickCapture = (event: MouseEvent) => {
      if (!suppressClickRef.current) return;
      suppressClickRef.current = false;
      event.preventDefault();
      event.stopPropagation();
    };

    updateScrollState();
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(onResize) : null;
    observer?.observe(container);
    if (content) observer?.observe(content);
    container.addEventListener("scroll", updateScrollState, { passive: true });
    container.addEventListener("wheel", onWheel, { passive: false });
    container.addEventListener("pointerdown", onPointerDown);
    container.addEventListener("click", onClickCapture, true);
    window.addEventListener("pointermove", onPointerMove);
    window.addEventListener("pointerup", onPointerEnd);
    window.addEventListener("pointercancel", onPointerEnd);
    return () => {
      observer?.disconnect();
      container.removeEventListener("scroll", updateScrollState);
      container.removeEventListener("wheel", onWheel);
      container.removeEventListener("pointerdown", onPointerDown);
      container.removeEventListener("click", onClickCapture, true);
      window.removeEventListener("pointermove", onPointerMove);
      window.removeEventListener("pointerup", onPointerEnd);
      window.removeEventListener("pointercancel", onPointerEnd);
    };
  }, [centerActive, updateScrollState]);

  useEffect(() => {
    if (!open) {
      mountedRef.current = false;
      return;
    }
    const smooth = mountedRef.current;
    mountedRef.current = true;
    centerActive(smooth, activeSection);
    updateScrollState();
    const raf = window.requestAnimationFrame(() => {
      centerActive(smooth, activeSection);
      updateScrollState();
    });
    return () => window.cancelAnimationFrame(raf);
  }, [activeSection, open, centerActive, updateScrollState]);

  const mask =
    fade.start && fade.end
      ? "[mask-image:linear-gradient(to_right,transparent,black_1.25rem,black_calc(100%-1.25rem),transparent)] md:[mask-image:none]"
      : fade.start
        ? "[mask-image:linear-gradient(to_right,transparent,black_1.25rem)] md:[mask-image:none]"
        : fade.end
          ? "[mask-image:linear-gradient(to_right,black_calc(100%-1.25rem),transparent)] md:[mask-image:none]"
          : undefined;

  return { scrollRef, contentRef, registerItem, mask, thumb };
}

/** 紧凑路径显示：保留最后两段便于一眼区分全局与项目配置，悬停 tooltip 查看完整绝对路径。 */
function shortConfigPath(fullPath: string): string {
  const normalized = fullPath.replaceAll("\\", "/");
  const parts = normalized.split("/").filter(Boolean);
  if (parts.length <= 2) return fullPath;
  return `…/${parts.slice(-2).join("/")}`;
}

export function ScopeSwitch({ doc }: { doc?: SettingsDocument }) {
  const t = useT();
  const scope = useSettings((state) => state.scope);
  const [copied, setCopied] = useState(false);

  const copyPath = () => {
    if (!doc?.path) return;
    void navigator.clipboard?.writeText(doc.path).then(() => {
      setCopied(true);
      toast.success(t("sd.path_copied"));
      window.setTimeout(() => setCopied(false), 1400);
    });
  };

  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 sm:flex-nowrap">
      <SegmentedControl<ConfigScope>
        size="xs"
        className="shrink-0 flex-nowrap"
        value={scope}
        onChange={(next) => useSettings.getState().setScope(next)}
        options={[
          { value: "global", label: t("sd.scope_global") },
          { value: "project", label: t("sd.scope_project") },
        ]}
      />
      {doc && (
        <button
          type="button"
          onClick={copyPath}
          title={doc.path}
          className="group/path inline-flex h-7 min-w-0 max-w-[200px] items-center gap-1 rounded-md px-1.5 font-mono text-2xs text-text-tertiary transition-colors hover:bg-surface-hover hover:text-foreground"
        >
          <span className="min-w-0 truncate">{shortConfigPath(doc.path)}</span>
          {copied ? (
            <CheckIcon className="size-3 shrink-0 text-success" />
          ) : (
            <CopyIcon className="size-3 shrink-0 opacity-0 transition-opacity group-hover/path:opacity-80 pointer-coarse:opacity-80 max-md:opacity-80" />
          )}
        </button>
      )}
    </div>
  );
}

function SearchResults({
  query,
  doc,
  cwd,
  pending,
  onJumpSection,
  onJumpProvider,
}: {
  query: string;
  doc?: SettingsDocument;
  cwd?: string;
  pending: boolean;
  onJumpSection: (section: SettingsSection) => void;
  onJumpProvider: (providerId: string, modelId?: string) => void;
}) {
  const t = useT();
  const needle = query.trim().toLowerCase();

  const localHits = useMemo(
    () =>
      LOCAL_SEARCH_ITEMS.filter((item) => {
        const hay = `${t(item.labelKey)} ${t(item.descKey)} ${item.keywords}`.toLowerCase();
        return hay.includes(needle);
      }),
    [needle, t],
  );

  const providerHits = useMemo(() => {
    if (!doc) return [];
    const hits: { providerId: string; modelId?: string }[] = [];
    const effective =
      typeof doc.effective === "object" && doc.effective !== null
        ? (doc.effective as Record<string, unknown>)
        : null;
    const root = effective?.providers;
    if (typeof root === "object" && root !== null && !Array.isArray(root)) {
      for (const [pid, pval] of Object.entries(root as Record<string, unknown>).toSorted(
        ([a], [b]) => a.localeCompare(b),
      )) {
        if (pid.toLowerCase().includes(needle)) {
          hits.push({ providerId: pid });
        }
        const models =
          typeof pval === "object" && pval !== null && !Array.isArray(pval)
            ? (pval as Record<string, unknown>).models
            : null;
        if (typeof models === "object" && models !== null && !Array.isArray(models)) {
          for (const mid of Object.keys(models).toSorted()) {
            if (
              mid.toLowerCase().includes(needle) ||
              `${pid}/${mid}`.toLowerCase().includes(needle)
            ) {
              hits.push({ providerId: pid, modelId: mid });
            }
          }
        }
      }
    }
    return hits.slice(0, 24);
  }, [doc, needle]);

  const groups = useMemo(() => {
    if (!doc) return [];
    const result: { section: SectionMeta; fields: ConfigField[] }[] = [];
    for (const section of SECTIONS) {
      const matcher = section.fields;
      // 跳过 Providers / Defaults / Advanced 避免重复平铺每个模型底下几十条 compat/extra_body。
      if (!matcher || section.id === "providers" || section.id === "advanced") continue;
      const fields = doc.fields
        .filter(
          (field) =>
            matcher(field) &&
            `${field.label} ${field.description} ${field.path.join(".")}`
              .toLowerCase()
              .includes(needle),
        )
        .slice(0, 30);
      if (fields.length > 0) result.push({ section, fields });
    }
    return result;
  }, [doc, needle]);

  if (localHits.length === 0 && providerHits.length === 0 && groups.length === 0) {
    if (pending) return <SettingsLoading />;
    return (
      <p className="py-16 text-center text-ui text-text-tertiary">{t("sd.no_match", { query })}</p>
    );
  }
  return (
    <div className="space-y-6">
      {localHits.length > 0 && (
        <section className="space-y-1.5">
          <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{t("sd.app_settings")}</h3>
          <div className="divide-y divide-border-subtle overflow-hidden rounded-xl bg-card ring-1 ring-inset ring-border-subtle">
            {localHits.map((hit) => {
              const secMeta = SECTIONS.find((s) => s.id === hit.section);
              return (
                <button
                  key={`${hit.section}:${hit.labelKey}`}
                  type="button"
                  onClick={() => onJumpSection(hit.section)}
                  className="flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left transition-colors hover:bg-surface-hover"
                >
                  <div className="min-w-0">
                    <div className="text-sm font-medium text-foreground">{t(hit.labelKey)}</div>
                    <p className="truncate text-xs text-muted-foreground">{t(hit.descKey)}</p>
                  </div>
                  <span className="shrink-0 text-xs text-brand">
                    {secMeta ? t(secMeta.label) : hit.section}
                  </span>
                </button>
              );
            })}
          </div>
        </section>
      )}
      {providerHits.length > 0 && (
        <section className="space-y-1.5">
          <h3 className="px-0.5 text-xs font-medium text-text-tertiary">Providers & Models</h3>
          <div className="divide-y divide-border-subtle overflow-hidden rounded-xl bg-card ring-1 ring-inset ring-border-subtle">
            {providerHits.map((hit) => (
              <button
                key={`${hit.providerId}/${hit.modelId ?? ""}`}
                type="button"
                onClick={() => onJumpProvider(hit.providerId, hit.modelId)}
                className="flex h-10 w-full items-center justify-between gap-3 px-4 text-left text-ui transition-colors hover:bg-surface-hover"
              >
                <span className="min-w-0 truncate font-mono text-xs text-foreground">
                  {hit.modelId ? `${hit.providerId} / ${hit.modelId}` : hit.providerId}
                </span>
                <span className="shrink-0 text-xs text-brand">{t("sp.open_in_providers")}</span>
              </button>
            ))}
          </div>
        </section>
      )}
      {doc &&
        groups.map(({ section, fields }) => (
          <section key={section.id} className="space-y-1.5">
            {section.id !== "pricing" && (
              <h3 className="px-0.5 text-xs font-medium text-text-tertiary">{t(section.label)}</h3>
            )}
            {section.id === "swarm" ? (
              <SwarmSection doc={doc} fields={fields} />
            ) : section.id === "pricing" ? (
              <PricingCatalogSection doc={doc} fields={fields} />
            ) : section.id === "sandbox" ? (
              <SettingsContent source={sandbox}>
                {(Sandbox) => <Sandbox doc={doc} fields={fields} cwd={cwd} onlyMatched />}
              </SettingsContent>
            ) : section.id === "worktrees" ? (
              <SettingsContent source={worktrees}>
                {(Worktrees) => <Worktrees doc={doc} fields={fields} onlyMatched />}
              </SettingsContent>
            ) : (
              <FieldList fields={fields} doc={doc} includeAdvanced />
            )}
          </section>
        ))}
    </div>
  );
}

export function SettingsDialog() {
  const t = useT();
  const reducedMotion = useReducedMotion();
  const mobile = useMobile();
  const touch = useTouchInput();
  const settings = useUi((state) => state.settings);
  const [section, setSection] = useState<SettingsSection>(settings.section ?? "general");
  const [query, setQuery] = useState("");
  const [sectionsOpen, setSectionsOpen] = useState(false);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const navScroll = useSettingsNavScroll(query ? null : section, settings.open);
  const network = section === "network" && !query;
  const { cwd, scope, doc, error, pending } = useActiveSettings(
    settings.open,
    network ? "global" : undefined,
  );

  // 分包晚于弹窗挂载时，桌面端补上正常打开时搜索框会获得的焦点；触屏/移动端跳过以免弹出虚拟键盘。
  useLayoutEffect(() => {
    const input = searchRef.current;
    if (!settings.open || !input || mobile || touch) return;
    const dialog = input.closest('[role="dialog"]');
    if (dialog?.querySelector('[data-slot="dialog-close"]') === document.activeElement) {
      input.focus();
    }
  }, [settings.open, mobile, touch]);

  useEffect(() => {
    if (!settings.open) {
      setSectionsOpen(false);
      flushSettings();
      return;
    }
    setSection(settings.section ?? "general");
    setQuery("");
  }, [settings.open, settings.section]);

  // 切换分区或搜索时将内容滚动区温和归顶，避免带着上一个分区的滚动位置进入新页面。
  useEffect(() => {
    void section;
    void query;
    if (scrollRef.current) scrollRef.current.scrollTop = 0;
  }, [section, query]);

  const meta = SECTIONS.find((item) => item.id === section) ?? SECTIONS[0];
  const local = Boolean(LOCAL_SECTIONS[section]) && !query;
  const page = query ? "__search__" : pending ? "loading" : section;

  const body = (() => {
    if (query) {
      return (
        <SearchResults
          query={query}
          doc={doc}
          cwd={cwd}
          pending={pending}
          onJumpSection={(target) => {
            setSection(target);
            setQuery("");
          }}
          onJumpProvider={(providerId, modelId) => {
            useSettings.getState().focusProvider(providerId, modelId);
            setSection("providers");
            setQuery("");
          }}
        />
      );
    }
    if (section === "general") return <GeneralSection activeCwd={cwd} />;
    if (section === "shortcuts") return <ShortcutsSection />;
    if (section === "image_playground")
      return (
        <SettingsContent source={imagePlayground}>
          {(ImageSettings) => <ImageSettings />}
        </SettingsContent>
      );
    if (!doc && error)
      return (
        <p className="rounded-lg bg-destructive/5 px-3 py-2 text-ui text-destructive">
          {t("sd.load_failed", { error })}
        </p>
      );
    if (pending) return <SettingsLoading />;
    if (!doc)
      return (
        <p className="py-16 text-center text-ui text-text-tertiary">{t("sd.not_connected")}</p>
      );
    if (section === "providers")
      return (
        <SettingsContent source={providers}>
          {(Providers) => <Providers doc={doc} />}
        </SettingsContent>
      );
    if (section === "roles") return <RolesSection doc={doc} />;
    if (section === "pricing")
      return <PricingCatalogSection doc={doc} fields={doc.fields.filter(isPricingField)} />;
    if (section === "swarm") return <SwarmSection doc={doc} />;
    if (section === "browser")
      return (
        <SettingsContent source={browser}>{(Browser) => <Browser doc={doc} />}</SettingsContent>
      );
    const fields = meta.fields ? doc.fields.filter(meta.fields) : [];
    if (section === "sandbox")
      return (
        <SettingsContent source={sandbox}>
          {(Sandbox) => <Sandbox doc={doc} fields={fields} cwd={cwd} />}
        </SettingsContent>
      );
    if (section === "worktrees")
      return (
        <SettingsContent source={worktrees}>
          {(Worktrees) => <Worktrees doc={doc} fields={fields} />}
        </SettingsContent>
      );
    return (
      <div className="space-y-6">
        {section === "plugins" && <PluginsOverview />}
        {section === "session" && (
          <SettingsContent source={storage}>{(Manager) => <Manager doc={doc} />}</SettingsContent>
        )}
        {fields.length > 0 ? (
          <FieldList fields={fields} doc={doc} includeAdvanced={section === "advanced"} />
        ) : (
          <p className="py-10 text-center text-ui text-text-tertiary">{t("sd.empty")}</p>
        )}
      </div>
    );
  })();

  return (
    <>
      <nav className="flex min-h-0 w-full shrink-0 flex-col border-b border-border-subtle bg-panel md:w-[220px] md:border-r md:border-b-0">
        <div className="p-3 pr-13 pb-2 md:pr-3">
          <label className="flex h-8 items-center gap-2 rounded-lg bg-accent/65 px-2.5 transition-colors hover:bg-accent focus-within:bg-accent">
            <SearchIcon className="size-3.5 shrink-0 text-text-tertiary" />
            <input
              ref={searchRef}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder={t("sd.search_ph")}
              className="min-w-0 flex-1 bg-transparent text-ui outline-none placeholder:text-text-tertiary"
            />
            {query && (
              <button
                type="button"
                onClick={() => setQuery("")}
                aria-label="Clear"
                className="flex size-6 shrink-0 items-center justify-center rounded text-text-tertiary transition-colors hover:text-foreground"
              >
                <XIcon className="size-3.5" />
              </button>
            )}
          </label>
        </div>
        <div className="flex min-h-0 items-center md:flex-1 md:flex-col md:items-stretch">
          <div
            ref={navScroll.scrollRef}
            className={cn(
              "flex min-h-0 min-w-0 flex-1 scroll-px-3 overflow-x-auto overflow-y-hidden overscroll-x-contain touch-pan-x px-2 py-1 [scrollbar-width:none] [-webkit-overflow-scrolling:touch] md:block md:overflow-x-hidden md:overflow-y-auto md:overscroll-contain md:touch-auto md:py-0 md:pb-3",
              navScroll.mask,
            )}
          >
            <div
              ref={navScroll.contentRef}
              className="flex w-max items-center gap-1 md:block md:w-auto md:space-y-4"
            >
              {NAV.map((group, groupIndex) => (
                <div key={group.group} className="flex shrink-0 items-center gap-1 md:block">
                  {groupIndex > 0 && (
                    <span
                      aria-hidden="true"
                      className="mx-1 h-4 w-px shrink-0 bg-border-subtle md:hidden"
                    />
                  )}
                  <div className="hidden px-2.5 pb-1 text-2xs font-medium text-text-tertiary md:block">
                    {t(group.group)}
                  </div>
                  {group.items.map((item) => {
                    const active = item.id === section && !query;
                    return (
                      <button
                        key={item.id}
                        ref={(node) => navScroll.registerItem(item.id, node)}
                        type="button"
                        aria-current={active ? "page" : undefined}
                        onClick={() => {
                          setSection(item.id);
                          setQuery("");
                        }}
                        className={cn(
                          "relative flex h-9 shrink-0 touch-pan-x items-center gap-2 rounded-lg px-2.5 text-ui whitespace-nowrap transition-colors md:h-8 md:w-full md:touch-auto md:gap-2.5 [&_svg]:size-4",
                          active
                            ? "font-medium text-foreground"
                            : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                        )}
                      >
                        {active &&
                          (reducedMotion || mobile ? (
                            <span
                              aria-hidden="true"
                              className="pointer-events-none absolute inset-0 rounded-lg bg-accent"
                            />
                          ) : (
                            <motion.span
                              layoutId="settings-nav-active"
                              aria-hidden="true"
                              transition={{ duration: 0.18, ease: EASE_OUT_EXPO }}
                              className="pointer-events-none absolute inset-0 rounded-lg bg-accent"
                            />
                          ))}
                        <span
                          className={cn(
                            "relative z-10 transition-colors",
                            active ? "text-foreground" : "text-text-tertiary",
                          )}
                        >
                          {item.icon}
                        </span>
                        <span className="relative z-10">{t(item.label)}</span>
                      </button>
                    );
                  })}
                </div>
              ))}
            </div>
          </div>

          {/* 移动端分组直达目录：19 个分区一键切换，无需反复横滑。 */}
          <div className="shrink-0 border-l border-border-subtle px-1.5 py-1 md:hidden">
            <Popover open={sectionsOpen} onOpenChange={setSectionsOpen}>
              <PopoverTrigger asChild>
                <button
                  type="button"
                  aria-label={t("sd.all_sections")}
                  title={t("sd.all_sections")}
                  className={cn(
                    "flex size-9 items-center justify-center rounded-lg text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground",
                    sectionsOpen && "bg-accent text-foreground",
                  )}
                >
                  <LayoutGridIcon className="size-4" />
                </button>
              </PopoverTrigger>
              <PopoverContent
                align="end"
                sideOffset={6}
                className="max-h-[min(70dvh,var(--radix-popover-content-available-height))] w-64 max-w-[calc(100vw-1.5rem)] overflow-y-auto rounded-xl bg-popover/95 p-2 backdrop-blur-md"
              >
                <div className="space-y-3">
                  {NAV.map((group) => (
                    <div key={group.group} className="space-y-0.5">
                      <div className="px-2 pb-0.5 text-2xs font-medium text-text-tertiary">
                        {t(group.group)}
                      </div>
                      {group.items.map((item) => {
                        const active = item.id === section && !query;
                        return (
                          <button
                            key={item.id}
                            type="button"
                            onClick={() => {
                              setSection(item.id);
                              setQuery("");
                              setSectionsOpen(false);
                            }}
                            className={cn(
                              "flex h-9 w-full items-center gap-2.5 rounded-lg px-2 text-left text-ui transition-colors [&_svg]:size-4",
                              active
                                ? "bg-accent font-medium text-foreground"
                                : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
                            )}
                          >
                            <span className={active ? "text-foreground" : "text-text-tertiary"}>
                              {item.icon}
                            </span>
                            <span className="min-w-0 flex-1 truncate">{t(item.label)}</span>
                            {active && (
                              <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />
                            )}
                          </button>
                        );
                      })}
                    </div>
                  ))}
                </div>
              </PopoverContent>
            </Popover>
          </div>
        </div>
        {/* 移动端横向滚动位置指示条：无原生滚动条时依然清楚可见可滚范围与当前位置。 */}
        {navScroll.thumb.visible && (
          <div aria-hidden="true" className="px-2.5 pb-1.5 md:hidden">
            <div className="relative h-0.5 w-full overflow-hidden rounded-full bg-border-subtle">
              <div
                className="absolute top-0 bottom-0 rounded-full bg-muted-foreground/45"
                style={{
                  width: `${navScroll.thumb.widthPct}%`,
                  left: `${navScroll.thumb.leftPct}%`,
                }}
              />
            </div>
          </div>
        )}
      </nav>

      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <header className="flex shrink-0 flex-col items-start justify-between gap-2 border-b border-border-subtle px-4 pt-3.5 pb-3 lg:flex-row lg:items-center lg:gap-4 md:px-7 md:pt-5 md:pr-14 md:pb-4">
          <div className="flex w-full min-w-0 flex-1 items-start justify-between gap-2 lg:block">
            <div className="min-w-0 flex-1">
              <DialogTitle>{query ? t("sd.search_title") : t(meta.label)}</DialogTitle>
              {query || meta.description ? (
                <DialogDescription className="mt-0.5 text-xs leading-5">
                  {query
                    ? t("sd.search_scope", {
                        scope: t(scope === "global" ? "sd.scope_global" : "sd.scope_project_short"),
                      })
                    : meta.description
                      ? t(meta.description)
                      : null}
                </DialogDescription>
              ) : (
                <DialogDescription className="sr-only">{t(meta.label)}</DialogDescription>
              )}
            </div>
            <div className="shrink-0 pt-0.5 lg:hidden">
              <SaveStatus compact />
            </div>
          </div>
          <div
            className={cn(
              "flex min-w-0 max-w-full flex-wrap items-center gap-x-2.5 gap-y-1 lg:shrink-0",
              (local || network) && "hidden lg:flex",
            )}
          >
            <div className="hidden lg:flex">
              <SaveStatus />
            </div>
            {!local && !network && <ScopeSwitch doc={doc} />}
          </div>
        </header>
        <div
          ref={scrollRef}
          className="min-h-0 min-w-0 flex-1 overflow-y-auto overscroll-contain bg-popover px-4 py-4 [contain:layout_paint] [overflow-wrap:anywhere] will-change-scroll md:px-7 md:py-5"
        >
          {error && (doc || query) && !local && (
            <p className="mb-3 text-xs text-destructive">{t("sd.load_failed", { error })}</p>
          )}
          <div key={local ? section : `${scope}:${page}`} className="moc-fade-in">
            {body}
          </div>
        </div>
      </div>
    </>
  );
}
