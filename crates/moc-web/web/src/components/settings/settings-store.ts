// 设置文档状态：全局 / 项目两份 SettingsDocument，本地优先乐观更新 + 后台单飞合并同步。
// 前端所有修改 0ms 生效且永不等待 RPC；同一 `(cwd, scope)` 最多同时存在 1 个在途保存，
// 连续编辑自动合并为单次尾随冲刷，失败时精准回滚并重读。

import { useEffect } from "react";
import { toast } from "sonner";
import { create } from "zustand";
import { useShallow } from "zustand/react/shallow";
import { t, useI18n } from "@/lib/i18n";
import { deriveOptimisticDoc, getPath, setPath } from "@/lib/settings-doc";
import { rpc } from "@/protocol/client";
import type { ConfigAction, ConfigReply, ConfigScope, SettingsDocument } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { invalidatePermissions } from "@/store/permissions";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";

type Doc = Record<string, unknown>;

/** 在途保存结束后若有后续编辑，等待一个极短静默窗把连续点击合并为一次写入。 */
const TRAILING_DEBOUNCE_MS = 120;
/** 持续连续编辑时的最长合并等待，避免长时间点击迟迟不保存。 */
const TRAILING_MAX_WAIT_MS = 600;

type SettingsState = {
  cwd: string;
  scope: ConfigScope;
  docs: Partial<Record<ConfigScope, SettingsDocument>>;
  errors: Partial<Record<ConfigScope, string>>;
  loading: Partial<Record<ConfigScope, boolean>>;
  /** 存在待保存或在途同步的 scope 数；>0 时顶栏显示「保存中」。 */
  saving: number;
  savedAt: number | null;
  /** 从搜索结果跳转至 Providers 时的目标上下文，被 ProvidersSection 消费后清空。 */
  providerFocus: { providerId: string; modelId?: string; nonce: number } | null;
  setScope: (scope: ConfigScope) => void;
  focusProvider: (providerId: string, modelId?: string) => void;
  clearProviderFocus: () => void;
};

export const useSettings = create<SettingsState>()((set) => ({
  cwd: "",
  scope: "global",
  docs: {},
  errors: {},
  loading: {},
  saving: 0,
  savedAt: null,
  providerFocus: null,
  setScope: (scope) => set({ scope }),
  focusProvider: (providerId, modelId) =>
    set({ providerFocus: { providerId, modelId, nonce: Date.now() } }),
  clearProviderFocus: () => set({ providerFocus: null }),
}));

export function useSettingsScope(cwd: string, scope: ConfigScope) {
  return useSettings(
    useShallow((state) => {
      const current = !cwd || state.cwd === cwd;
      const doc = current ? state.docs[scope] : undefined;
      const error = current ? state.errors[scope] : undefined;
      const pending = !doc && !error && Boolean(cwd || state.loading[scope]);
      return { doc, error, pending };
    }),
  );
}

/** 标签切换不一定修改会话内容，设置弹窗和插件页都要单独订阅活动标签。 */
export function useActiveSettings(open = true, targetScope?: ConfigScope) {
  const active = useTabs((state) => state.active);
  const activeCwd = useTranscript((state) => state.bySession[active ?? ""]?.info.cwd);
  const coreCwd = useConnection((state) => state.config?.cwd);
  const cwd = activeCwd || coreCwd || "";
  const locale = useI18n((state) => state.locale);
  const scope = useSettings((state) => targetScope ?? state.scope);
  const view = useSettingsScope(cwd, scope);
  useEffect(() => {
    void locale;
    if (open && cwd) void loadSettings(cwd);
  }, [open, cwd, locale]);
  return { cwd, scope, ...view };
}

type ScopeSync = {
  key: string;
  cwd: string;
  scope: ConfigScope;
  /** 最近一次经服务端确认的权威文档（提供 revision、模板与失败回滚基线）。 */
  committed: SettingsDocument;
  /** 当前前端展示的乐观文档。 */
  local: SettingsDocument;
  /** 本地改动单调递增代数；> committedGen 表示尚有未确认改动。 */
  localGen: number;
  /** 服务端已确认保存的最高代数。 */
  committedGen: number;
  /** 当前在途保存或回滚重读 Promise（保证同一 scope 严格单飞，绝不并发踩踏）。 */
  flight: Promise<void> | null;
  /** 尾随合并防抖定时器句柄。 */
  debounceTimer: number | null;
  /** 当前未保存改动的起始时间戳（用于 MAX_WAIT 上限）。 */
  dirtySince: number | null;
  /** 显式要求跳过尾随静默窗立即冲刷（如关闭设置弹窗）。 */
  flushNow: boolean;
};

const slots = new Map<string, ScopeSync>();
let unloadBound = false;

function slotKey(cwd: string, scope: ConfigScope): string {
  return `${cwd}\0${scope}`;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function isSlotPending(slot: ScopeSync): boolean {
  return slot.flight !== null || slot.debounceTimer !== null || slot.localGen > slot.committedGen;
}

function onBeforeUnload(event: BeforeUnloadEvent): void {
  event.preventDefault();
}

function syncSavingIndicator(): void {
  let pending = 0;
  for (const slot of slots.values()) {
    if (isSlotPending(slot)) pending += 1;
  }
  if (useSettings.getState().saving !== pending) {
    useSettings.setState({ saving: pending });
  }
  if (typeof window === "undefined") return;
  if (pending > 0 && !unloadBound) {
    window.addEventListener("beforeunload", onBeforeUnload);
    unloadBound = true;
  } else if (pending === 0 && unloadBound) {
    window.removeEventListener("beforeunload", onBeforeUnload);
    unloadBound = false;
  }
}

function currentProjectDoc(cwd: string): Doc | undefined {
  const state = useSettings.getState();
  if (state.cwd !== cwd) return undefined;
  const doc = state.docs.project?.document;
  return doc && typeof doc === "object" && !Array.isArray(doc) ? (doc as Doc) : undefined;
}

function resolveSlot(cwd: string, scope: ConfigScope): ScopeSync | null {
  const storeDoc = useSettings.getState().docs[scope];
  if (!storeDoc) return null;
  const key = slotKey(cwd, scope);
  const existing = slots.get(key);
  if (existing && existing.local === storeDoc) {
    return existing;
  }
  // 外部（或测试）直接替换了 store 文档时重锚 slot，避免跨会话/跨用例残留旧基线。
  if (existing?.debounceTimer !== null && existing?.debounceTimer !== undefined) {
    window.clearTimeout(existing.debounceTimer);
  }
  const fresh: ScopeSync = {
    key,
    cwd,
    scope,
    committed: storeDoc,
    local: storeDoc,
    localGen: 0,
    committedGen: 0,
    flight: null,
    debounceTimer: null,
    dirtySince: null,
    flushNow: false,
  };
  slots.set(key, fresh);
  return fresh;
}

async function readScope(scope: ConfigScope, cwd: string): Promise<SettingsDocument> {
  const action: ConfigAction = { action: "read", scope, cwd };
  const reply = await rpc.call<ConfigReply>("config/manage", action);
  if (reply.kind !== "settings") throw new Error(t("sd.bad_reply"));
  return reply.data;
}

// 一次只展示一个工作目录。每次重读独立标记两个范围，旧回包不能覆盖新读取或本地保存。
const reads: Partial<Record<ConfigScope, Promise<SettingsDocument>>> = {};

async function refreshScope(cwd: string, scope: ConfigScope): Promise<void> {
  const initial = useSettings.getState();
  const slot = slots.get(slotKey(cwd, scope));
  if (initial.cwd !== cwd || (slot && isSlotPending(slot))) return;
  const request = readScope(scope, cwd);
  reads[scope] = request;
  useSettings.setState((state) => ({
    loading: { ...state.loading, [scope]: true },
    errors: { ...state.errors, [scope]: undefined },
  }));
  let fresh: SettingsDocument | undefined;
  let error: string | undefined;
  try {
    fresh = await request;
  } catch (reason) {
    error = errorText(reason);
  }
  if (reads[scope] !== request) return;
  delete reads[scope];
  const state = useSettings.getState();
  if (state.cwd !== cwd) return;
  const unchanged = state.docs[scope] === initial.docs[scope];
  useSettings.setState({
    loading: { ...state.loading, [scope]: false },
    ...(unchanged && fresh && { docs: { ...state.docs, [scope]: fresh } }),
    ...(unchanged && error && { errors: { ...state.errors, [scope]: error } }),
  });
}

function shouldFlushImmediately(slot: ScopeSync): boolean {
  return slot.dirtySince !== null && Date.now() - slot.dirtySince >= TRAILING_MAX_WAIT_MS;
}

function scheduleTrailingFlush(slot: ScopeSync): void {
  if (slot.debounceTimer !== null) {
    window.clearTimeout(slot.debounceTimer);
    slot.debounceTimer = null;
  }
  if (shouldFlushImmediately(slot)) {
    startFlight(slot);
    return;
  }
  const remainingMax =
    slot.dirtySince === null
      ? TRAILING_DEBOUNCE_MS
      : Math.max(0, TRAILING_MAX_WAIT_MS - (Date.now() - slot.dirtySince));
  const delay = Math.min(TRAILING_DEBOUNCE_MS, remainingMax);
  slot.debounceTimer = window.setTimeout(() => {
    slot.debounceTimer = null;
    if (slot.flight === null && slot.localGen > slot.committedGen) {
      startFlight(slot);
    } else if (!isSlotPending(slot)) {
      slots.delete(slot.key);
      syncSavingIndicator();
    }
  }, delay);
  syncSavingIndicator();
}

function startFlight(slot: ScopeSync): void {
  if (slot.debounceTimer !== null) {
    window.clearTimeout(slot.debounceTimer);
    slot.debounceTimer = null;
  }
  slot.flushNow = false;
  const flight = runFlight(slot);
  slot.flight = flight;
  syncSavingIndicator();
}

async function runFlight(slot: ScopeSync): Promise<void> {
  const sentGen = slot.localGen;
  const sentDoc = slot.local.document;
  const revision = slot.committed.revision;
  let failed = false;
  try {
    const action: ConfigAction = {
      action: "save",
      scope: slot.scope,
      cwd: slot.cwd,
      document: sentDoc,
      revision,
    };
    const reply = await rpc.call<ConfigReply>("config/manage", action);
    if (reply.kind !== "settings") throw new Error(t("sd.bad_reply"));

    slot.committed = reply.data;
    slot.committedGen = sentGen;
    slot.dirtySince = slot.localGen > sentGen ? (slot.dirtySince ?? Date.now()) : null;
    invalidatePermissions();

    if (slot.localGen === sentGen) {
      // 同步期间没有新的本地改动：直接采用服务端权威文档（含完整 fields 与 revision）。
      slot.local = reply.data;
    } else {
      // 用户在同步期间继续编辑：保留本地领先文档，只吸收服务端新 revision、模板与 fields。
      const projectDoc = slot.scope === "global" ? currentProjectDoc(slot.cwd) : undefined;
      slot.local = deriveOptimisticDoc(reply.data, slot.local.document, slot.scope, projectDoc);
    }

    if (useSettings.getState().cwd === slot.cwd) {
      useSettings.setState((prev) => ({
        docs: { ...prev.docs, [slot.scope]: slot.local },
        errors: { ...prev.errors, [slot.scope]: undefined },
        ...(slot.localGen === sentGen ? { savedAt: Date.now() } : {}),
      }));
    }

    if (slot.localGen === sentGen) {
      void useConnection
        .getState()
        .refreshConfig({ fresh: true })
        .catch(() => undefined);
      const otherScope: ConfigScope = slot.scope === "global" ? "project" : "global";
      const state = useSettings.getState();
      if (state.docs[otherScope] || state.loading[otherScope]) {
        void refreshScope(slot.cwd, otherScope);
      }
    }
  } catch (error) {
    failed = true;
    toast.error(t("sd.save_failed", { error: errorText(error) }));
    // 回滚到上次确认快照，避免界面残留未保存的乐观值。
    const rollbackGen = slot.localGen + 1;
    slot.local = slot.committed;
    slot.localGen = rollbackGen;
    slot.committedGen = rollbackGen;
    slot.dirtySince = null;
    if (useSettings.getState().cwd === slot.cwd) {
      useSettings.setState((prev) => ({
        docs: { ...prev.docs, [slot.scope]: slot.committed },
      }));
    }
    // 串行重读以修复外部修改引起的 revision 冲突；重读期间若有新编辑则保留新编辑。
    try {
      const fresh = await readScope(slot.scope, slot.cwd);
      slot.committed = fresh;
      if (slot.localGen === rollbackGen) {
        slot.local = fresh;
      } else {
        const projectDoc = slot.scope === "global" ? currentProjectDoc(slot.cwd) : undefined;
        slot.local = deriveOptimisticDoc(fresh, slot.local.document, slot.scope, projectDoc);
      }
      if (useSettings.getState().cwd === slot.cwd) {
        useSettings.setState((prev) => ({
          docs: { ...prev.docs, [slot.scope]: slot.local },
          errors: { ...prev.errors, [slot.scope]: undefined },
        }));
      }
    } catch {
      // 断线等场景下重读失败，保留当前已确认快照。
    }
  } finally {
    slot.flight = null;
    if (slot.localGen > slot.committedGen) {
      if (failed || slot.flushNow || shouldFlushImmediately(slot)) {
        startFlight(slot);
      } else {
        scheduleTrailingFlush(slot);
      }
    } else if (slot.debounceTimer === null) {
      slots.delete(slot.key);
    }
    syncSavingIndicator();
  }
}

/** 同目录重开继续使用已显示的文档，两个范围各自就绪即可编辑。 */
export async function loadSettings(cwd: string): Promise<void> {
  const scopes = ["global", "project"] as const;
  if (useSettings.getState().cwd !== cwd) {
    const docs: SettingsState["docs"] = {};
    for (const scope of scopes) {
      delete reads[scope];
      const slot = slots.get(slotKey(cwd, scope));
      if (slot && isSlotPending(slot)) docs[scope] = slot.local;
    }
    useSettings.setState({ cwd, docs, loading: {}, errors: {} });
  }
  await Promise.all(scopes.map((scope) => refreshScope(cwd, scope)));
}

/** 立即冲刷所有处于尾随合并窗口的待保存改动（如关闭设置弹窗时调用）。 */
export function flushSettings(): void {
  for (const slot of slots.values()) {
    if (slot.debounceTimer !== null) {
      startFlight(slot);
    } else if (slot.flight !== null && slot.localGen > slot.committedGen) {
      slot.flushNow = true;
    }
  }
}

/**
 * 本地立即应用改动并在后台异步合并同步。
 * 调用方无需等待 RPC 即可继续交互；失败时由 store 自动回滚并弹出错误提示。
 */
export function writeSettings(
  mutate: (doc: Doc) => Doc,
  label?: string,
  targetScope?: ConfigScope,
): Promise<boolean> {
  const state = useSettings.getState();
  const scope = targetScope ?? state.scope;
  const cwd = state.cwd;
  const slot = resolveSlot(cwd, scope);
  if (!slot) return Promise.resolve(false);

  const nextDocument = mutate(slot.local.document);
  if (nextDocument === slot.local.document) {
    return Promise.resolve(true);
  }
  const projectDoc = scope === "global" ? currentProjectDoc(cwd) : undefined;
  const nextLocal = deriveOptimisticDoc(slot.committed, nextDocument, scope, projectDoc);

  slot.local = nextLocal;
  slot.localGen += 1;
  if (slot.dirtySince === null) slot.dirtySince = Date.now();

  if (useSettings.getState().cwd === cwd) {
    useSettings.setState((prev) => ({
      docs: { ...prev.docs, [scope]: nextLocal },
    }));
  }
  if (label) toast.success(label);

  if (slot.flight === null && slot.debounceTimer === null) {
    // 空闲首改立即发送（leading-edge），后续连点合并进尾随冲刷。
    startFlight(slot);
  } else if (slot.flight === null) {
    scheduleTrailingFlush(slot);
  } else {
    syncSavingIndicator();
  }
  return Promise.resolve(true);
}

/** 写一个字段；`undefined` 删除该键（回落到继承值 / 默认值）。 */
export function writeField(
  path: string[],
  value: unknown,
  targetScope?: ConfigScope,
): Promise<boolean> {
  return writeSettings((doc) => setPath(doc, path, value), undefined, targetScope);
}

const executablePath = ["tools", "browser", "executable"];
const cdpPath = ["tools", "browser", "cdp_url"];

/** 两种来源共用一个选择器；切回本地时不能让继承的 CDP 地址继续生效。 */
export function selectBrowser(target?: string, scope = useSettings.getState().scope) {
  const inherited = useSettings.getState().docs[scope]?.inherited;
  if (target && /^(https?|wss?):\/\//i.test(target)) {
    return writeField(cdpPath, target, scope);
  }
  const auto = target === "auto" && (getPath(inherited, executablePath) ?? "auto") === "auto";
  const clear = target !== undefined && getPath(inherited, cdpPath) ? "" : undefined;
  return writeSettings(
    (doc) => {
      const next = setPath(doc, executablePath, auto ? undefined : target);
      return setPath(next, cdpPath, clear);
    },
    undefined,
    scope,
  );
}
/** 校验通过后只写发起时的范围；切换目录或该路径已被修改时，丢弃过期结果。 */
export function captureExecutableWrite(path: string[]) {
  const { cwd, scope, docs } = useSettings.getState();
  const original = getPath(docs[scope]?.document, path);
  const browser = path.join(".") === "tools.browser.executable";
  const originalCdp = getPath(docs[scope]?.document, cdpPath);
  return async (value: string) => {
    const current = useSettings.getState();
    if (current.cwd !== cwd || getPath(current.docs[scope]?.document, path) !== original) {
      return false;
    }
    if (browser) {
      if (getPath(current.docs[scope]?.document, cdpPath) !== originalCdp) return false;
      return selectBrowser(value, scope);
    }
    return writeField(path, value, scope);
  };
}

/**
 * 执行删除类修改并弹出带「撤回」按钮的提示；点击撤回基于最新文档精确恢复原节点。
 */
export async function writeSettingsWithUndo(
  mutate: (doc: Doc) => Doc,
  restore: (doc: Doc) => Doc,
  message: string,
  restoredMessage: string,
  targetScope?: ConfigScope,
): Promise<boolean> {
  const scope = targetScope ?? useSettings.getState().scope;
  const ok = await writeSettings(mutate, undefined, scope);
  if (ok) {
    toast.success(message, {
      action: {
        label: t("sp.undo"),
        onClick: () => {
          void writeSettings(restore, restoredMessage, scope);
        },
      },
    });
  }
  return ok;
}
