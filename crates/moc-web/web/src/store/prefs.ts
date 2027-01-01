// webui 前端状态：界面偏好与用户手动添加的工作区目录。
// 持久化在 core 侧 `~/.moc/web.toml`，经 web/state、web/state_save RPC 读写；
// localStorage 只剩主题的首帧镜像和待迁移的旧版 key。
//
// 多端一致性：core 在保存成功后向其余连接广播 web/state_updated；
// 同一浏览器的标签页再经 BroadcastChannel 互通一遍（任一通道送达即可，
// revision 是内容哈希，重复文档在 adopt 里去重）。

import { toast } from "sonner";
import { create } from "zustand";
import { normalizeFontPref } from "@/lib/fonts";
import { t } from "@/lib/i18n";
import { clientListeners, rpc } from "@/protocol/client";
import type {
  SessionPermission,
  WebChatWidth,
  WebContextIndicator,
  WebDetailLevel,
  WebHistoryScope,
  WebSketchStyle,
  WebState,
  WebStateDocument,
  WebWorkCollapse,
} from "@/protocol/types";
import { useSessionMeta } from "./session-meta";
import { resetThreadDetail } from "./thread-scroll";

export type Theme = "system" | "light" | "dark";
export type ChatWidth = WebChatWidth;
const CONTEXT_INDICATORS: readonly WebContextIndicator[] = [
  "classic",
  "percent",
  "pie",
  "zones",
  "level",
];
/** 运行中按 Enter：插队补充到当前提示（steer），或中断后作为下一条提示（interrupt）。 */
export type RunningEnter = "steer" | "interrupt";

export const DEFAULT_FONT_SIZE = 14;
export const MIN_FONT_SIZE = 12;
export const MAX_FONT_SIZE = 20;

export const DEFAULT_CODE_FONT_SIZE = 13;
export const MIN_CODE_FONT_SIZE = 11;
export const MAX_CODE_FONT_SIZE = 20;

export function clampFontSize(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_FONT_SIZE;
  return Math.min(MAX_FONT_SIZE, Math.max(MIN_FONT_SIZE, Math.round(value)));
}

export function clampCodeFontSize(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_CODE_FONT_SIZE;
  return Math.min(MAX_CODE_FONT_SIZE, Math.max(MIN_CODE_FONT_SIZE, Math.round(value)));
}

export type Prefs = {
  theme: Theme;
  /** 界面与正文字体：空串自动选择；支持 `system-ui`、`noto-sans-sc`、`serif`、`mono`、上传或本机字体。 */
  fontFamily: string;
  /** 代码、文件编辑器与终端等宽字体偏好：空串跟随系统等宽；支持 `uploaded:<id>` 或自定义字体族。 */
  codeFontFamily: string;
  /** 界面基准字号（px，12–20），全局各级字号按比例联动。 */
  fontSize: number;
  /** 代码块、文件编辑器与终端的等宽字号（px，11–20）。 */
  codeFontSize: number;
  /** 对话正文与输入框的最大列宽档位。 */
  chatWidth: ChatWidth;
  runningEnter: RunningEnter;
  /** 运行中互换 Enter 与 Ctrl+Enter：Enter 排队，Ctrl+Enter 按 runningEnter 发送。 */
  queueOnEnter: boolean;
  historyScope: WebHistoryScope;
  autoSortWorkspaces: boolean;
  notify: boolean;
  /** 仅原样保留旧版 web.toml 的权限字段，不能作为新会话的默认值。 */
  permission: SessionPermission;
  /** 思考块显示档位。 */
  thinkingDetail: WebDetailLevel;
  /** 工具块显示档位。 */
  toolDetail: WebDetailLevel;
  workCollapse: WebWorkCollapse;
  /** 允许在主对话中渲染交互式 widget，并向模型暴露组件能力与文档。 */
  widgets: boolean;
  /** 允许在主对话中渲染矢量画板 sketch，并向模型暴露画板能力与文档。 */
  sketches: boolean;
  /** 全局画板默认视觉风格预设（Agent 出图与手动打开画板共用）。 */
  sketchStyle: WebSketchStyle;
  /** 开启后向顶层 WebUI 会话系统提示词追加可视化倾向提醒，按复杂度引导选用 Mermaid、画板或 HTML 组件。 */
  visualBoost: boolean;
  /** 输入框状态条上下文占用指示器的样式。 */
  contextIndicator: WebContextIndicator;
};

type PrefsStore = Prefs & {
  /** 用户手动添加的工作区目录。 */
  workspaces: string[];
  /** 是否已至少从 Core 读回过一次 `web.toml`（避免未加载手动工作区前误裁剪侧栏目录）。 */
  loaded: boolean;
  set: (patch: Partial<Prefs>) => void;
  addWorkspace: (cwd: string) => void;
  removeWorkspace: (cwd: string) => void;
};

/** 首帧主题与外观镜像：index.html 在 JS 起来前读它防闪屏，权威来源是 web.toml。 */
const THEME_MIRROR_KEY = "moc-web-theme";
const APPEARANCE_MIRROR_KEY = "moc-web-appearance";
/** 旧版 localStorage key；web.toml 尚不存在时迁上去，之后作废。 */
const LEGACY_PREFS_KEY = "moc-web-prefs";
const LEGACY_WORKSPACES_KEY = "dsh-workspaces-paths";

/** 最近一次 web/state 返回的版本戳；null 表示还没读到，不能写。 */
let revision: string | null = null;
let queue: Promise<unknown> = Promise.resolve();
/** 本地单调递增代数与已确认代数；localGen > syncedGen 表示尚有未保存的乐观改动。 */
let localGen = 0;
let syncedGen = 0;
/** 队列尾部是否已挂好一次合并同步任务，防止高频连点堆积多余的 web/state_save RPC。 */
let syncScheduled = false;
/** 同浏览器标签页互通；BroadcastChannel 不可用时只靠服务端广播。 */
const channel =
  typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel("moc-web-state");

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function cleanPath(cwd: string): string {
  return cwd.trim().replace(/(.)[\\/]+$/, "$1");
}

function mirrorAppearance(
  prefs: Pick<Prefs, "theme" | "fontSize" | "codeFontSize" | "chatWidth">,
): void {
  try {
    localStorage.setItem(THEME_MIRROR_KEY, prefs.theme);
    let existing: Record<string, unknown> = {};
    try {
      const parsed: unknown = JSON.parse(localStorage.getItem(APPEARANCE_MIRROR_KEY) ?? "null");
      if (parsed && typeof parsed === "object") existing = parsed as Record<string, unknown>;
    } catch {
      // 忽略损坏的旧镜像
    }
    localStorage.setItem(
      APPEARANCE_MIRROR_KEY,
      JSON.stringify({
        ...existing,
        fontSize: prefs.fontSize,
        codeFontSize: prefs.codeFontSize,
        chatWidth: prefs.chatWidth,
      }),
    );
  } catch {
    // 写不进去时只影响下次打开的首帧
  }
}

function toWire(prefs: Prefs, workspaces: string[]): WebState {
  return {
    theme: prefs.theme,
    font_family: normalizeFontPref(prefs.fontFamily),
    code_font_family: normalizeFontPref(prefs.codeFontFamily),
    font_size: clampFontSize(prefs.fontSize),
    code_font_size: clampCodeFontSize(prefs.codeFontSize),
    chat_width: prefs.chatWidth,
    active_submit: prefs.runningEnter === "steer" ? "steering" : "interrupt",
    queue_on_enter: prefs.queueOnEnter,
    history_scope: prefs.historyScope,
    auto_sort_workspaces: prefs.autoSortWorkspaces,
    notify: prefs.notify,
    permission: prefs.permission,
    thinking_detail: prefs.thinkingDetail,
    tool_detail: prefs.toolDetail,
    work_collapse: prefs.workCollapse,
    widgets: prefs.widgets,
    sketches: prefs.sketches,
    sketch_style: prefs.sketchStyle,
    visual_boost: prefs.visualBoost,
    context_indicator: prefs.contextIndicator,
    workspaces,
  };
}

function fromWire(state: WebState): Prefs {
  const chatWidth: ChatWidth =
    state.chat_width === "wide" || state.chat_width === "full" ? state.chat_width : "standard";
  const sketchStyle: WebSketchStyle =
    state.sketch_style === "clean" || state.sketch_style === "blueprint"
      ? state.sketch_style
      : "hand_drawn";
  return {
    // 全字段 serde(default)：缺省键采用与 Rust `Default for WebState` 相同的默认值。
    theme: state.theme ?? "system",
    fontFamily: normalizeFontPref(state.font_family),
    codeFontFamily: normalizeFontPref(state.code_font_family),
    fontSize: clampFontSize(state.font_size ?? DEFAULT_FONT_SIZE),
    codeFontSize: clampCodeFontSize(state.code_font_size ?? DEFAULT_CODE_FONT_SIZE),
    chatWidth,
    runningEnter: state.active_submit === "interrupt" ? "interrupt" : "steer",
    queueOnEnter: state.queue_on_enter ?? false,
    historyScope: state.history_scope ?? "workspace",
    autoSortWorkspaces: state.auto_sort_workspaces ?? false,
    notify: state.notify ?? false,
    permission: state.permission ?? "full",
    thinkingDetail: state.thinking_detail ?? "brief",
    toolDetail: state.tool_detail === "hidden" ? "hidden" : "brief",
    workCollapse: state.work_collapse ?? "previous",
    widgets: state.widgets ?? true,
    sketches: state.sketches ?? true,
    sketchStyle,
    visualBoost: state.visual_boost ?? true,
    contextIndicator: CONTEXT_INDICATORS.includes(state.context_indicator as WebContextIndicator)
      ? (state.context_indicator as WebContextIndicator)
      : "zones",
  };
}

function apply(doc: WebStateDocument): void {
  revision = doc.revision;
  const prefs = fromWire(doc.state);
  usePrefs.setState({ ...prefs, workspaces: doc.state.workspaces ?? [], loaded: true });
  mirrorAppearance(prefs);
}

/**
 * 采用一份外来文档（服务端广播 / BroadcastChannel / 重读）。
 *
 * revision 是内容哈希：相同 revision 即相同内容，天然去重——广播与
 * BroadcastChannel 可能双路送达，第二次到达直接丢弃。丢弃本地未确认的
 * 乐观改动时提示一次；保存方自己的回显不经过这里，乐观更新保持领先。
 */
function adopt(doc: WebStateDocument): void {
  if (doc.revision === revision) return;
  if (localGen > syncedGen) {
    syncedGen = localGen;
    toast.info(t("prefs.overwritten"));
  }
  apply(doc);
  channel?.postMessage(doc);
}

function scheduleSync(): void {
  localGen += 1;
  if (syncScheduled) return;
  syncScheduled = true;
  queue = queue.then(async () => {
    syncScheduled = false;
    if (localGen <= syncedGen) return;
    await sync();
  });
}

async function sync(): Promise<void> {
  if (revision === null) await read();
  if (revision === null) return;
  const sentGen = localGen;
  const {
    workspaces,
    theme,
    fontFamily,
    codeFontFamily,
    fontSize,
    codeFontSize,
    chatWidth,
    runningEnter,
    queueOnEnter,
    historyScope,
    autoSortWorkspaces,
    notify,
    permission,
    thinkingDetail,
    toolDetail,
    workCollapse,
    widgets,
    sketches,
    sketchStyle,
    visualBoost,
    contextIndicator,
  } = usePrefs.getState();
  try {
    const doc = await rpc.call<WebStateDocument>("web/state_save", {
      revision,
      state: toWire(
        {
          theme,
          fontFamily,
          codeFontFamily,
          fontSize,
          codeFontSize,
          chatWidth,
          runningEnter,
          queueOnEnter,
          historyScope,
          autoSortWorkspaces,
          notify,
          permission,
          thinkingDetail,
          toolDetail,
          workCollapse,
          widgets,
          sketches,
          sketchStyle,
          visualBoost,
          contextIndicator,
        },
        workspaces,
      ),
    });
    // 服务端原样回显，只收版本戳；乐观更新保持领先。
    revision = doc.revision;
    syncedGen = Math.max(syncedGen, sentGen);
    // core 不回推保存方自己；同浏览器的其他标签页经 BroadcastChannel 拿一份。
    channel?.postMessage(doc);
  } catch (error) {
    // 冲突或掉线：以服务端为准重读，乐观改动随之作废。
    await read();
    toast.error(t("prefs.save_failed", { error: errorText(error) }));
  }
}

function readLegacy(): { prefs: Partial<Prefs>; workspaces: string[] } {
  const prefs: Partial<Prefs> = {};
  try {
    const raw = JSON.parse(localStorage.getItem(LEGACY_PREFS_KEY) ?? "null");
    // zustand persist 包成 { state, version }，同时兼容裸对象。
    const state = (raw?.state ?? raw ?? {}) as Record<string, unknown>;
    if (state.theme === "system" || state.theme === "light" || state.theme === "dark") {
      prefs.theme = state.theme;
    }
    if (state.runningEnter === "steer" || state.runningEnter === "interrupt") {
      prefs.runningEnter = state.runningEnter;
    }
    if (typeof state.notify === "boolean") prefs.notify = state.notify;
    if (typeof state.expandThinking === "boolean") {
      prefs.thinkingDetail = state.expandThinking ? "full" : "brief";
    }
  } catch {
    // 解析失败按没有旧数据处理
  }
  let workspaces: string[] = [];
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(LEGACY_WORKSPACES_KEY) ?? "[]");
    if (Array.isArray(parsed)) {
      workspaces = parsed.filter((item): item is string => typeof item === "string");
    }
  } catch {
    // 解析失败按没有旧数据处理
  }
  return { prefs, workspaces };
}

function clearLegacy(): void {
  try {
    localStorage.removeItem(LEGACY_PREFS_KEY);
    localStorage.removeItem(LEGACY_WORKSPACES_KEY);
  } catch {
    // 清不掉时旧 key 留在原地，下次仍会尝试迁移
  }
}

/** web.toml 还不存在时把旧 localStorage 数据迁上去；写失败保留旧 key 下次再试。 */
async function migrate(doc: WebStateDocument): Promise<WebStateDocument> {
  const { prefs, workspaces } = readLegacy();
  if (Object.keys(prefs).length === 0 && workspaces.length === 0) return doc;
  const state = toWire({ ...fromWire(doc.state), ...prefs }, [
    ...new Set([...workspaces, ...(doc.state.workspaces ?? [])]),
  ]);
  try {
    const saved = await rpc.call<WebStateDocument>("web/state_save", {
      revision: doc.revision,
      state,
    });
    clearLegacy();
    return saved;
  } catch {
    return doc;
  }
}

async function read(): Promise<void> {
  try {
    let doc = await rpc.call<WebStateDocument>("web/state", {});
    if (doc.exists) clearLegacy();
    else doc = await migrate(doc);
    adopt(doc);
  } catch (error) {
    toast.error(t("prefs.load_failed", { error: errorText(error) }));
  }
}

export const usePrefs = create<PrefsStore>()((set, get) => ({
  theme: "system",
  fontFamily: "",
  codeFontFamily: "",
  fontSize: DEFAULT_FONT_SIZE,
  codeFontSize: DEFAULT_CODE_FONT_SIZE,
  chatWidth: "standard",
  runningEnter: "steer",
  queueOnEnter: false,
  historyScope: "workspace",
  autoSortWorkspaces: false,
  notify: false,
  permission: "full",
  thinkingDetail: "brief",
  toolDetail: "brief",
  workCollapse: "previous",
  widgets: true,
  sketches: true,
  sketchStyle: "hand_drawn",
  visualBoost: true,
  contextIndicator: "zones",
  workspaces: [],
  loaded: false,

  set: (patch) => {
    const normalized: Partial<Prefs> = { ...patch };
    if (normalized.fontFamily !== undefined) {
      normalized.fontFamily = normalizeFontPref(normalized.fontFamily);
    }
    if (normalized.codeFontFamily !== undefined) {
      normalized.codeFontFamily = normalizeFontPref(normalized.codeFontFamily);
    }
    if (normalized.fontSize !== undefined) {
      normalized.fontSize = clampFontSize(normalized.fontSize);
    }
    if (normalized.codeFontSize !== undefined) {
      normalized.codeFontSize = clampCodeFontSize(normalized.codeFontSize);
    }
    set(normalized);
    if (
      normalized.theme !== undefined ||
      normalized.fontSize !== undefined ||
      normalized.codeFontSize !== undefined ||
      normalized.chatWidth !== undefined
    ) {
      mirrorAppearance(get());
    }
    scheduleSync();
  },

  addWorkspace: (cwd) => {
    const clean = cleanPath(cwd);
    if (!clean || get().workspaces.includes(clean)) return;
    set({ workspaces: [clean, ...get().workspaces] });
    scheduleSync();
  },

  removeWorkspace: (cwd) => {
    const clean = cleanPath(cwd);
    set({ workspaces: get().workspaces.filter((item) => item !== clean) });
    scheduleSync();
  },
}));

usePrefs.subscribe(({ workspaces, toolDetail, thinkingDetail }, previous) => {
  if (toolDetail !== previous.toolDetail) resetThreadDetail("tools");
  if (thinkingDetail !== previous.thinkingDetail) resetThreadDetail("thinking");
  if (workspaces !== previous.workspaces)
    useSessionMeta.getState().trackEmptyWorkspaces(workspaces);
});

// 每次握手（含重连）后重读：覆盖掉线期间别处的改动。
clientListeners.ready.add(() => {
  queue = queue.then(read);
});

// 服务端广播：其他连接保存成功后推来的新文档。
rpc.on("web/state_updated", (doc) => adopt(doc));

// 同浏览器标签页互通：任一标签页的采用结果都透给其余标签页。
channel?.addEventListener("message", (event: MessageEvent<WebStateDocument>) => {
  adopt(event.data);
});
