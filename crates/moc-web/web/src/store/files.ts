// 文件分页的状态：根（工作区/会话空间）、按需加载的目录树、打开的文件标签。
//
// 树节点只在展开时才拉取；标签内容（utf8 正文与 mtime）按会话记忆在内存里，
// 会话空间整体只读。刷新信号统一 debounce 300ms 后重拉已展开目录。

import { toast } from "sonner";
import { create } from "zustand";
import type { FileTarget } from "@/lib/file-target";
import { t } from "@/lib/i18n";
import { uploadFile } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import { ErrorCode } from "@/protocol/errors";
import type {
  FsCreateFileResult,
  FsDirEntry,
  FsListDirsResult,
  FsReadFileResult,
  FsRenameResult,
  FsStatResult,
  FsWriteFileResult,
  ResourceListBatchResult,
  ResourceListResult,
  ResourceReadResult,
} from "@/protocol/types";
import { useLayout } from "./layout";
import { getActiveTab, selectSessionPanel, tabKey, usePanel } from "./panel";
import { registerSessionCleanup } from "./session-cleanup";
import { useSessions } from "./sessions";
import { subscribeSessionUpdate } from "./subscriptions";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";

/** 树根的两种来源。 */
export type FileRoot = { kind: "workspace"; cwd: string } | { kind: "session"; sessionId: string };

/** 树节点：key 是 fs 绝对路径或资源 URI。 */
export type TreeNode = {
  key: string;
  name: string;
  kind: "dir" | "file";
  /** 目录节点已加载过的子项；未加载为 undefined。 */
  children?: TreeNode[];
  /** 工作区目录缓存包含隐藏项时为 true。 */
  showHidden?: boolean;
  /** 本次列举失败时的错误文本。 */
  error?: string;
  title?: string | null;
  description?: string | null;
};

/** 已打开文件的查看/编辑状态（正文只记 utf8；二进制只记元信息）。 */
export type OpenFile = {
  target: FileTarget;
  /** 预览标签（斜体、会被替换）；pin 后固定。 */
  preview: boolean;
  loading: boolean;
  error?: string;
  encoding: "utf8" | "binary";
  /** 服务端返回的原始字节数与 mtime。 */
  size: number;
  modifiedMs?: number | null;
  truncated: boolean;
  /** utf8 正文（已加载才有）。 */
  content?: string;
  /** 编辑中的草稿；与 content 不等即未保存。 */
  draft?: string;
  /** 磁盘被外部修改的提示：dirty 时提示冲突，clean 时静默重载。 */
  diskConflict?: boolean;
  /** 请求跳转的行号。 */
  line?: number;
  /** 行号跳转的触发计数：同一文件再带 line 打开时自增，让编辑器重滚。 */
  lineNonce: number;
  /** 每次点击都产生新请求，同一标题也能重复定位。 */
  heading?: { text: string };
};

export function targetKey(target: FileTarget): string {
  return target.kind === "fs" ? `fs:${target.path}` : `res:${target.uri}`;
}

export type SessionFiles = {
  root: "workspace" | "session";
  /** 展开的目录 key 集合（fs 路径或资源 URI）。 */
  expanded: Record<string, boolean>;
  /** key → 节点缓存；根目录 key 是 cwd 或 ""。 */
  nodes: Record<string, TreeNode>;
  /** 面向用户资源的自然语言标题缓存（uri → title），由 resource/list 填充供标签条与 Overview 共用。 */
  resourceTitles?: Record<string, string>;
  /** 各目录是否正在加载。 */
  loading: Record<string, boolean>;
  /** 打开的标签（按顺序）。 */
  tabs: OpenFile[];
  /** 当前激活的标签 key。 */
  active?: string;
  /** 窄面板层叠模式的当前视图；有标签打开时为 editor。 */
  stackedView: "tree" | "editor";
  /** 重新打开同一标签也要在窄面板中露出正文。 */
  editorRequested?: boolean;
  /** 外部定位可能先于目录加载完成，目标行挂载后再接收焦点。 */
  treeSelection?: { key: string; reveal: boolean };
  /** 正在 inline 输入名字的节点（新建/重命名）。 */
  naming?: {
    parentKey: string;
    name: string;
    kind: "new-file" | "new-dir" | "rename";
    fromKey?: string;
  };
  /** 正在删除确认的目标。 */
  deleting?: { key: string; name: string };
  /** 关闭未保存标签的确认框。 */
  closing?: { key: string; title: string };
  /** 关闭整个会话前，汇总所有未保存的工作区文件。 */
  closingSession?: boolean;
  /** 上传遇到同名文件的覆盖确认。 */
  uploadConfirm?: { dir: string; files: File[]; index: number; name: string };
};

export type FilesState = {
  /** 每个会话一份；key=sessionId。 */
  bySession: Record<string, SessionFiles>;
};

const EMPTY_SESSION: SessionFiles = {
  root: "workspace",
  expanded: {},
  nodes: {},
  resourceTitles: {},
  loading: {},
  tabs: [],
  stackedView: "tree",
};

function session(state: FilesState, sessionId: string): SessionFiles {
  return state.bySession[sessionId] ?? EMPTY_SESSION;
}

export const useFiles = create<FilesState>()(() => ({ bySession: {} }));

function patch(sessionId: string, recipe: (files: SessionFiles) => SessionFiles): void {
  useFiles.setState((state) => ({
    bySession: { ...state.bySession, [sessionId]: recipe(session(state, sessionId)) },
  }));
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function setFileRoot(sessionId: string, root: "workspace" | "session"): void {
  patch(sessionId, (files) => ({ ...files, root, treeSelection: undefined }));
}

export function selectTreeNode(sessionId: string, key: string): void {
  patch(sessionId, (files) => ({ ...files, treeSelection: { key, reveal: false } }));
}

export function clearEditorRequest(sessionId: string): void {
  patch(sessionId, (files) => ({ ...files, editorRequested: false }));
}

/** 记住服务端从资源头部提取的自然语言标题；仅在有实质变更时写入，避免多余重渲染。 */
export function rememberResourceTitles(
  sessionId: string,
  entries: ReadonlyArray<{ uri: string; title?: string | null }>,
): void {
  const existing = session(useFiles.getState(), sessionId).resourceTitles ?? {};
  let changed = false;
  for (const entry of entries) {
    const title = entry.title?.trim();
    if (title && existing[entry.uri] !== title) {
      changed = true;
      break;
    }
  }
  if (!changed) return;
  patch(sessionId, (files) => {
    const next = { ...files.resourceTitles };
    for (const entry of entries) {
      const title = entry.title?.trim();
      if (title) next[entry.uri] = title;
    }
    return { ...files, resourceTitles: next };
  });
}

export function patchFileTab(sessionId: string, key: string, update: Partial<OpenFile>): void {
  patch(sessionId, (files) => ({
    ...files,
    tabs: files.tabs.map((tab) => (targetKey(tab.target) === key ? { ...tab, ...update } : tab)),
  }));
}

/** 展开/收起一个目录节点；展开时未加载则拉取子项。 */
export function toggleDir(sessionId: string, root: FileRoot, node: TreeNode, open?: boolean): void {
  const files = session(useFiles.getState(), sessionId);
  const expanded = { ...files.expanded };
  expanded[node.key] = open ?? !expanded[node.key];
  patch(sessionId, (current) => ({ ...current, expanded }));
  const cached = files.nodes[node.key];
  const stale =
    root.kind === "workspace" && cached?.showHidden !== useLayout.getState().filesShowHidden;
  if (expanded[node.key] && (!cached?.children || stale)) {
    void loadDir(sessionId, root, node.key);
  }
}

function nodeFromFs(entry: FsDirEntry): TreeNode {
  return { key: entry.path, name: entry.name, kind: entry.kind };
}

function nodeFromResource(entry: ResourceListResult["entries"][number]): TreeNode {
  return {
    key: entry.uri,
    name: entry.name,
    kind: entry.kind,
    title: entry.title,
    description: entry.description,
  };
}

/** 每个目录最近一次列举的序号：迟到的旧响应不得覆盖较新的列举。 */
const dirSeq = new Map<string, number>();

// 目录列举与元信息探测共用并发上限与等待队列，避免展开多目录或重刷时打满协议槽位。
const MAX_CONCURRENT_FS_BATCH = 4;
const DIR_BATCH_CHUNK = 64;
const STAT_BATCH_CHUNK = 256;
let fsRunning = 0;
const fsWaiters: Array<() => void> = [];

async function withFsSlot<T>(task: () => Promise<T>): Promise<T> {
  if (fsRunning >= MAX_CONCURRENT_FS_BATCH) {
    await new Promise<void>((resolve) => {
      fsWaiters.push(resolve);
    });
  }
  fsRunning += 1;
  try {
    return await task();
  } finally {
    fsRunning -= 1;
    fsWaiters.shift()?.();
  }
}

type PendingDirItem = {
  key: string;
  seqKey: string;
  seq: number;
  waiters: PromiseWithResolvers<TreeNode[]>[];
};

type PendingDirGroup = {
  sessionId: string;
  root: FileRoot;
  showHidden: boolean | undefined;
  items: Map<string, PendingDirItem>;
};

const pendingDirGroups = new Map<string, PendingDirGroup>();

function dirGroupKey(sessionId: string, root: FileRoot, showHidden: boolean | undefined): string {
  const scope = root.kind === "workspace" ? root.cwd : "";
  return `${sessionId}\n${root.kind}\n${scope}\n${showHidden === undefined ? "" : showHidden ? "1" : "0"}`;
}

function isDirEntryActive(
  sessionId: string,
  showHidden: boolean | undefined,
  entry: PendingDirItem,
): boolean {
  const stillHidden =
    showHidden === undefined || showHidden === useLayout.getState().filesShowHidden;
  return (
    stillHidden &&
    dirSeq.get(entry.seqKey) === entry.seq &&
    sessionId in useFiles.getState().bySession
  );
}

function settleWaiters(entry: PendingDirItem, children: TreeNode[]): void {
  for (const waiter of entry.waiters) waiter.resolve(children);
}

function flushDirGroup(groupKey: string): void {
  const group = pendingDirGroups.get(groupKey);
  if (!group) return;
  pendingDirGroups.delete(groupKey);
  const { sessionId, root, showHidden } = group;
  const entries = [...group.items.values()];
  for (let start = 0; start < entries.length; start += DIR_BATCH_CHUNK) {
    const chunk = entries.slice(start, start + DIR_BATCH_CHUNK);
    void withFsSlot(() => executeDirBatch(sessionId, root, showHidden, chunk));
  }
}

async function executeDirBatch(
  sessionId: string,
  root: FileRoot,
  showHidden: boolean | undefined,
  chunk: PendingDirItem[],
): Promise<void> {
  const paths = chunk.map((entry) => entry.key);
  const isCurrent = () =>
    showHidden === undefined || showHidden === useLayout.getState().filesShowHidden;
  try {
    const nodeUpdates: Array<{ key: string; children?: TreeNode[]; error?: string }> = [];
    const results = new Map<string, TreeNode[]>();
    if (root.kind === "workspace") {
      const reply = await rpc.call<FsListDirsResult>("fs/list_dirs", {
        paths,
        include_files: true,
        show_hidden: showHidden,
      });
      if (!isCurrent()) {
        for (const entry of chunk) settleWaiters(entry, []);
        return;
      }
      for (let index = 0; index < chunk.length; index += 1) {
        const entry = chunk[index];
        const item = reply.items[index];
        if (!isDirEntryActive(sessionId, showHidden, entry)) {
          settleWaiters(entry, []);
          continue;
        }
        if (item?.result) {
          const children = item.result.entries.map(nodeFromFs);
          nodeUpdates.push({ key: entry.key, children });
          results.set(entry.key, children);
        } else {
          nodeUpdates.push({ key: entry.key, error: item?.error ?? t("rpc.failed") });
          results.set(entry.key, []);
        }
      }
    } else {
      const reply = await rpc.call<ResourceListBatchResult>("resource/list_batch", {
        session_id: sessionId,
        uris: paths,
      });
      const titleEntries: Array<{ uri: string; title?: string | null }> = [];
      for (let index = 0; index < chunk.length; index += 1) {
        const entry = chunk[index];
        const item = reply.items[index];
        if (!isDirEntryActive(sessionId, showHidden, entry)) {
          settleWaiters(entry, []);
          continue;
        }
        if (item?.result) {
          const children = item.result.entries.map(nodeFromResource);
          titleEntries.push(...item.result.entries);
          nodeUpdates.push({ key: entry.key, children });
          results.set(entry.key, children);
        } else {
          nodeUpdates.push({ key: entry.key, error: item?.error ?? t("rpc.failed") });
          results.set(entry.key, []);
        }
      }
      if (titleEntries.length > 0) rememberResourceTitles(sessionId, titleEntries);
    }
    if (nodeUpdates.length > 0) {
      patch(sessionId, (files) => {
        const nodes = { ...files.nodes };
        const loading = { ...files.loading };
        for (const update of nodeUpdates) {
          const prev = nodes[update.key] ?? { key: update.key, name: update.key, kind: "dir" };
          nodes[update.key] =
            update.children !== undefined
              ? { ...prev, children: update.children, showHidden, error: undefined }
              : { ...prev, error: update.error };
          loading[update.key] = false;
        }
        return { ...files, nodes, loading };
      });
    }
    for (const entry of chunk) settleWaiters(entry, results.get(entry.key) ?? []);
  } catch (error) {
    if (!isCurrent()) {
      for (const entry of chunk) settleWaiters(entry, []);
      return;
    }
    const message = errorText(error);
    const failed = chunk.filter((entry) => isDirEntryActive(sessionId, showHidden, entry));
    if (failed.length > 0) {
      patch(sessionId, (files) => {
        const nodes = { ...files.nodes };
        const loading = { ...files.loading };
        for (const entry of failed) {
          nodes[entry.key] = {
            ...(nodes[entry.key] ?? { key: entry.key, name: entry.key, kind: "dir" }),
            error: message,
          };
          loading[entry.key] = false;
        }
        return { ...files, nodes, loading };
      });
    }
    for (const entry of chunk) settleWaiters(entry, []);
  }
}

/** 拉取一个目录的子项并更新节点缓存；同微任务内的多个目录自动合并为批量请求并受并发上限约束。 */
export function loadDir(sessionId: string, root: FileRoot, key: string): Promise<TreeNode[]> {
  const showHidden = root.kind === "workspace" ? useLayout.getState().filesShowHidden : undefined;
  const seqKey = `${sessionId}\n${key}`;
  const seq = (dirSeq.get(seqKey) ?? 0) + 1;
  dirSeq.set(seqKey, seq);
  patch(sessionId, (files) => ({ ...files, loading: { ...files.loading, [key]: true } }));

  const groupKey = dirGroupKey(sessionId, root, showHidden);
  let group = pendingDirGroups.get(groupKey);
  if (!group) {
    group = { sessionId, root, showHidden, items: new Map() };
    pendingDirGroups.set(groupKey, group);
    queueMicrotask(() => flushDirGroup(groupKey));
  }
  const waiter = Promise.withResolvers<TreeNode[]>();
  const existing = group.items.get(key);
  if (existing) {
    existing.seq = seq;
    existing.waiters.push(waiter);
  } else {
    group.items.set(key, { key, seqKey, seq, waiters: [waiter] });
  }
  return waiter.promise;
}

/** 重拉当前根及同源的已展开目录。 */
export function refreshExpanded(sessionId: string, root: FileRoot): void {
  const files = session(useFiles.getState(), sessionId);
  const rootKey = root.kind === "workspace" ? root.cwd : "";
  const keys = new Set([rootKey]);
  for (const [key, expanded] of Object.entries(files.expanded)) {
    const isResource = /^[\w+.-]+:\/\//.test(key);
    if (expanded && (root.kind === "session") === isResource) keys.add(key);
  }
  for (const key of keys) void loadDir(sessionId, root, key);
}

// ---------- 标签与文件操作 ----------

// 每份缓冲独占一个 target，路径相同的标签关闭再打开也不会接收旧响应。
function currentBuffer(sessionId: string, target: FileTarget): OpenFile | undefined {
  return session(useFiles.getState(), sessionId).tabs.find((tab) => tab.target === target);
}

function fileByKey(sessionId: string, key: string): OpenFile | undefined {
  return session(useFiles.getState(), sessionId).tabs.find((tab) => targetKey(tab.target) === key);
}

/** 每份缓冲只接收最后一次读取；释放缓冲时一并释放请求标记。 */
const pendingReads = new WeakMap<FileTarget, symbol>();

/** 读一份文件/资源内容并填进标签。 */
export async function loadFileContent(
  sessionId: string,
  target: FileTarget,
  background = false,
): Promise<void> {
  const tab = currentBuffer(sessionId, target);
  if (!tab || (background && tab.loading)) return;
  const key = targetKey(target);
  const request = Symbol();
  pendingReads.set(target, request);
  const isLatest = () => pendingReads.get(target) === request && currentBuffer(sessionId, target);
  try {
    const result =
      target.kind === "fs"
        ? await rpc.call<FsReadFileResult>("fs/read_file", { path: target.path })
        : await rpc.call<ResourceReadResult>("resource/read", {
            session_id: sessionId,
            uri: target.uri,
          });
    if (!isLatest()) return;
    if (
      background &&
      !tab.error &&
      tab.modifiedMs === result.modified_ms &&
      tab.content === result.content
    )
      return;
    patchFileTab(sessionId, key, {
      loading: false,
      error: undefined,
      diskConflict: undefined,
      encoding: result.encoding,
      size: result.size,
      modifiedMs: result.modified_ms,
      truncated: result.truncated,
      content: result.content ?? undefined,
      draft: target.kind === "fs" ? (result.content ?? undefined) : undefined,
    });
  } catch (error) {
    if (background || !isLatest()) return;
    patchFileTab(sessionId, key, { loading: false, error: errorText(error) });
  }
}

/** 确保某文件已在内存缓冲中加载（用于刷新后从持久化 panel 恢复文件标签）。 */
export function ensureFileLoaded(sessionId: string, target: FileTarget): void {
  if (fileByKey(sessionId, targetKey(target))) return;
  const tab: OpenFile = {
    target: { ...target },
    preview: false,
    loading: true,
    encoding: "utf8",
    size: 0,
    truncated: false,
    lineNonce: 0,
  };
  patch(sessionId, (current) => ({ ...current, tabs: [...current.tabs, tab] }));
  void loadFileContent(sessionId, tab.target);
}

export function hasFileEdits(tab: OpenFile): tab is OpenFile & {
  target: { kind: "fs"; path: string };
  draft: string;
} {
  return tab.target.kind === "fs" && tab.draft !== undefined && tab.draft !== tab.content;
}

export function isFileDirty(sessionId: string, key: string): boolean {
  const tab = fileByKey(sessionId, key);
  return Boolean(tab && hasFileEdits(tab));
}

export function askCloseSessionFiles(sessionId: string): boolean {
  if (!session(useFiles.getState(), sessionId).tabs.some(hasFileEdits)) return false;
  patch(sessionId, (files) => ({ ...files, closing: undefined, closingSession: true }));
  return true;
}

export function dismissFileClose(sessionId: string): void {
  const pending = useFiles.getState().bySession[sessionId];
  if (!pending?.closing && !pending?.closingSession) return;
  patch(sessionId, (files) => ({ ...files, closing: undefined, closingSession: false }));
}

export async function saveSessionFiles(sessionId: string): Promise<boolean> {
  const files = session(useFiles.getState(), sessionId);
  for (const tab of files.tabs.filter(hasFileEdits)) {
    const key = targetKey(tab.target);
    const current = currentBuffer(sessionId, tab.target);
    if (!current || current.draft !== tab.draft) return false;
    if (!(await saveFile(sessionId, key)) || isFileDirty(sessionId, key)) {
      // 让用户在对应文件处理冲突或继续编辑保存期间产生的新草稿。
      if (currentBuffer(sessionId, tab.target)) openFile(sessionId, tab.target, { pin: true });
      return false;
    }
  }
  return true;
}

export function askCloseDirtyFile(sessionId: string, key: string): void {
  const tab = fileByKey(sessionId, key);
  if (!tab) return;
  patch(sessionId, (current) => ({
    ...current,
    closing: { key, title: titleOf(tab.target) },
  }));
}

/** 释放已关闭文件标签对应的内容缓冲。 */
export function disposeFileBuffer(sessionId: string, key: string): void {
  patch(sessionId, (current) => {
    const tabs = current.tabs.filter((item) => targetKey(item.target) !== key);
    const last = tabs.at(-1);
    const active =
      current.active === key ? (last ? targetKey(last.target) : undefined) : current.active;
    const closing = current.closing?.key === key ? undefined : current.closing;
    return { ...current, tabs, active, closing };
  });
}

function rootForTarget(sessionId: string, target: FileTarget): FileRoot {
  if (target.kind === "resource") return { kind: "session", sessionId };
  const cwd =
    sessionId === "draft-session"
      ? useSessions.getState().draftSession?.cwd
      : useTranscript.getState().bySession[sessionId]?.info.cwd;
  return { kind: "workspace", cwd: cwd ?? "" };
}

/**
 * 打开文件的统一入口：加载文件缓冲 → 在检查面板打开对应标签 → 同步文件树根与展开路径。
 * `pin` 打开为正式标签，否则是预览标签（同组再开别的预览会被替换）。
 */
export function openFile(
  sessionId: string,
  target: FileTarget,
  options: { line?: number; heading?: string; pin?: boolean } = {},
): void {
  const root = rootForTarget(sessionId, target);

  const key = targetKey(target);
  const existing = fileByKey(sessionId, key);
  const heading = options.heading ? { text: options.heading } : undefined;
  if (existing) {
    patchFileTab(sessionId, key, {
      preview: options.pin ? false : existing.preview,
      heading,
      line: heading ? undefined : (options.line ?? existing.line),
      lineNonce: options.line !== undefined ? existing.lineNonce + 1 : existing.lineNonce,
    });
    if (existing.error && !existing.loading && !hasFileEdits(existing)) {
      void reloadFromDisk(sessionId, key);
    }
  } else {
    const tab: OpenFile = {
      target: { ...target },
      preview: !options.pin,
      loading: true,
      encoding: "utf8",
      size: 0,
      truncated: false,
      heading,
      line: options.line,
      lineNonce: options.line !== undefined ? 1 : 0,
    };
    patch(sessionId, (current) => ({
      ...current,
      tabs: [...current.tabs, tab],
      active: key,
    }));
    void loadFileContent(sessionId, tab.target);
  }
  const result = usePanel
    .getState()
    .openTab(sessionId, { kind: "file", target }, { preview: !options.pin });
  if (result.replaced?.kind === "file") {
    disposeFileBuffer(sessionId, targetKey(result.replaced.target));
  }
  patch(sessionId, (current) => ({
    ...current,
    root: root.kind,
    treeSelection: current.treeSelection?.reveal ? undefined : current.treeSelection,
    active: key,
    stackedView: "editor",
    editorRequested: selectSessionPanel(usePanel.getState(), sessionId).explorer !== null,
  }));
  // 树里展开到该文件所在的各级目录。
  expandTo(sessionId, root, target.kind === "fs" ? target.path : target.uri);
}

/**
 * 原地切换当前文件标签（主要用于计划 v1 ↔ v2 版本切换）：
 * 保留标签位置与固定状态，避免标签栏堆叠多个同名旧版计划。
 */
export function switchFileTab(
  sessionId: string,
  oldTarget: FileTarget,
  newTarget: FileTarget,
): void {
  const oldFileKey = targetKey(oldTarget);
  const newFileKey = targetKey(newTarget);
  if (oldFileKey === newFileKey) return;
  ensureFileLoaded(sessionId, newTarget);
  const oldPanelKey = tabKey({ kind: "file", target: oldTarget });
  const newRef = { kind: "file", target: newTarget } as const;
  const panel = selectSessionPanel(usePanel.getState(), sessionId);
  const hasOld =
    panel.groups.primary.tabs.some((item) => item.key === oldPanelKey) ||
    panel.groups.secondary.tabs.some((item) => item.key === oldPanelKey);
  if (hasOld) {
    usePanel.getState().replaceTabRef(sessionId, oldPanelKey, newRef);
    disposeFileBuffer(sessionId, oldFileKey);
    patch(sessionId, (current) => ({ ...current, active: newFileKey, stackedView: "editor" }));
  } else {
    openFile(sessionId, newTarget, { pin: true });
  }
}

/** 只定位文件树，不打开标签；目录引用还要展开该目录自身。 */
export function revealInExplorer(sessionId: string, target: FileTarget, directory = false): void {
  const root = rootForTarget(sessionId, target);
  const key = target.kind === "fs" ? target.path : target.uri;
  usePanel.getState().setExplorer(sessionId, "files");
  patch(sessionId, (files) => ({
    ...files,
    root: root.kind,
    stackedView: "tree",
    editorRequested: false,
    treeSelection: { key, reveal: true },
    expanded: directory ? { ...files.expanded, [key]: true } : files.expanded,
  }));
  expandTo(sessionId, root, key);
  if (directory) void loadDir(sessionId, root, key);
}

export function revealSessionNamespace(sessionId: string, uri: string): void {
  revealInExplorer(sessionId, { kind: "resource", uri }, true);
}

export function revealDir(sessionId: string, path: string): void {
  revealInExplorer(sessionId, { kind: "fs", path }, true);
}

/** 沿 key 的各级父目录依次展开并加载。 */
export function expandTo(sessionId: string, root: FileRoot, key: string): void {
  const files = session(useFiles.getState(), sessionId);
  const expanded = { ...files.expanded };
  const parents: string[] = [];
  if (root.kind === "workspace") {
    let dir = parentPath(key);
    const base = root.cwd;
    if (!base) return;
    while (dir && dir !== base && isSameOrWithinPath(dir, base)) {
      parents.unshift(dir);
      dir = parentPath(dir);
    }
    parents.unshift(base);
  } else {
    // 资源 URI：local://a/b → local://a、local://
    const match = /^([a-z]+:\/\/)(.*)$/.exec(key);
    if (!match) return;
    const segments = match[2].split("/").filter(Boolean);
    let uri = match[1];
    parents.push("");
    if (uri !== "artifact://" && uri !== key) parents.push(uri);
    for (let index = 0; index < segments.length - 1; index++) {
      uri = `${uri}${uri.endsWith("/") ? "" : "/"}${segments[index]}`;
      parents.push(uri);
    }
  }
  for (const parent of parents) expanded[parent] = true;
  patch(sessionId, (files2) => ({ ...files2, expanded }));
  for (const parent of parents) {
    if (!files.nodes[parent]?.children) void loadDir(sessionId, root, parent);
  }
}

export function parentPath(path: string): string {
  const index = path.replace(/[\\/]+$/, "").lastIndexOf("/");
  return index > 0 ? path.slice(0, index) : index === 0 ? "/" : "";
}

export function activateTab(sessionId: string, key: string): void {
  patch(sessionId, (files) => ({ ...files, active: key, stackedView: "editor" }));
  usePanel.getState().activateTab(sessionId, `file:${key}`);
}

export function closeTab(sessionId: string, key: string, force = false): void {
  const tab = fileByKey(sessionId, key);
  if (!tab) {
    usePanel.getState().closeTab(sessionId, `file:${key}`);
    return;
  }
  if (!force && hasFileEdits(tab)) {
    patch(sessionId, (current) => ({
      ...current,
      closing: { key, title: titleOf(tab.target) },
    }));
    return;
  }
  usePanel.getState().closeTab(sessionId, `file:${key}`);
  disposeFileBuffer(sessionId, key);
}

function titleOf(target: FileTarget): string {
  const raw = target.kind === "fs" ? target.path : target.uri;
  return raw.split("/").filter(Boolean).at(-1) ?? raw;
}

/** 编辑草稿；首次改动把预览标签转正。 */
export function setDraft(sessionId: string, key: string, draft: string): void {
  patch(sessionId, (current) => ({
    ...current,
    tabs: current.tabs.map((item) =>
      targetKey(item.target) === key ? { ...item, draft, preview: false } : item,
    ),
  }));
  usePanel.getState().promotePreview(sessionId, `file:${key}`);
}

/** 每标签一条保存队列：并发调用按序执行，后到的保存等前一次写入完成后再读最新标签。
 * 否则两个请求带着同一个 expected_modified_ms 必有一方收到 FileConflict 误报磁盘冲突，
 * 而且服务端 mtime 检查与写入非原子，双成功时迟到响应还可能把 modifiedMs 回退。 */
type SaveQueue = { sessionId: string; tail: Promise<void> };
const saveQueues = new WeakMap<FileTarget, SaveQueue>();

/** 保存：mtime 乐观锁；-32016 时打 diskConflict 标记交给 UI 出 banner。 */
export async function saveFile(
  sessionId: string,
  key: string,
  overwrite = false,
): Promise<boolean> {
  const target = fileByKey(sessionId, key)?.target;
  if (target?.kind !== "fs") return false;
  const queue = saveQueues.get(target) ?? { sessionId, tail: Promise.resolve() };
  saveQueues.set(target, queue);
  const queued = queue.tail.then(() => doSave(queue, target, overwrite));
  queue.tail = queued.then(
    () => undefined,
    () => undefined,
  );
  // 关闭回调只对发起保存的那份缓冲生效，转正或重新打开后不能关掉新标签。
  return (await queued) && Boolean(currentBuffer(sessionId, target));
}

async function doSave(
  queue: SaveQueue,
  target: Extract<FileTarget, { kind: "fs" }>,
  overwrite: boolean,
): Promise<boolean> {
  const key = targetKey(target);
  const tab = currentBuffer(queue.sessionId, target);
  if (!tab || tab.loading || tab.draft === undefined) return false;
  try {
    const result = await rpc.call<FsWriteFileResult>("fs/write_file", {
      path: target.path,
      content: tab.draft,
      expected_modified_ms: overwrite ? undefined : tab.modifiedMs,
    });
    if (!currentBuffer(queue.sessionId, target)) return false;
    patchFileTab(queue.sessionId, key, {
      content: tab.draft,
      size: result.size,
      modifiedMs: result.modified_ms,
      diskConflict: undefined,
      error: undefined,
    });
    return true;
  } catch (error) {
    if (!currentBuffer(queue.sessionId, target)) return false;
    const conflict =
      typeof error === "object" &&
      error !== null &&
      "code" in error &&
      (error as { code?: number }).code === ErrorCode.FileConflict;
    if (conflict) {
      patchFileTab(queue.sessionId, key, { diskConflict: true });
    } else {
      toast.error(t("files.save_failed", { error: errorText(error) }));
    }
    return false;
  }
}

/** 放弃本地草稿，读磁盘版本。 */
export async function reloadFromDisk(sessionId: string, key: string): Promise<void> {
  const tab = fileByKey(sessionId, key);
  if (!tab) return;
  patchFileTab(sessionId, key, { loading: true });
  await loadFileContent(sessionId, tab.target);
}

/** 自动刷新信号到来：干净文件 mtime 变了静默重载；脏文件打冲突标记。 */
/** 探测打开文件的磁盘/会话工件变更；工作区文件合并为单次 `fs/stat`，资源读取走共享并发上限。 */
export function noteExternalChange(sessionId: string): void {
  const fsProbes: Array<{ key: string; path: string; probedMs: number | null | undefined }> = [];
  for (const tab of session(useFiles.getState(), sessionId).tabs) {
    if (tab.target.kind === "resource") {
      // 可写会话工件（artifact://artifacts/*、artifact://widgets/*.html 与 artifact://sketches/*.json）支持热刷新。
      if (
        !tab.target.uri.startsWith("artifact://widgets/") &&
        !tab.target.uri.startsWith("artifact://sketches/") &&
        !tab.target.uri.startsWith("artifact://artifacts/")
      )
        continue;
      void withFsSlot(() => loadFileContent(sessionId, tab.target, true));
      continue;
    }
    fsProbes.push({ key: targetKey(tab.target), path: tab.target.path, probedMs: tab.modifiedMs });
  }
  for (let start = 0; start < fsProbes.length; start += STAT_BATCH_CHUNK) {
    const chunk = fsProbes.slice(start, start + STAT_BATCH_CHUNK);
    void withFsSlot(() =>
      rpc.call<FsStatResult>("fs/stat", { paths: chunk.map((item) => item.path) }),
    )
      .then((reply) => {
        const current = session(useFiles.getState(), sessionId);
        for (let index = 0; index < chunk.length; index += 1) {
          const probe = chunk[index];
          const stat = reply.items[index];
          if (!stat || stat.error) continue;
          const now = current.tabs.find((item) => targetKey(item.target) === probe.key);
          // 探测期间已有读取/保存同步过 mtime：这次结果已过时。
          if (!now || now.modifiedMs !== probe.probedMs || stat.modified_ms === now.modifiedMs) {
            continue;
          }
          if (hasFileEdits(now)) patchFileTab(sessionId, probe.key, { diskConflict: true });
          else void reloadFromDisk(sessionId, probe.key);
        }
      })
      .catch(() => {});
  }
}

// ---------- 树操作 ----------

export function startNaming(sessionId: string, naming: SessionFiles["naming"]): void {
  patch(sessionId, (files) => ({ ...files, naming }));
}

export function cancelNaming(sessionId: string): void {
  patch(sessionId, (files) => ({ ...files, naming: undefined }));
}

/** 目录树缓存 key 同步改名：节点自身的 key 与子孙节点的 key 都按路径前缀重映射。 */
function remapTreeNode(remap: (path: string) => string, node: TreeNode): TreeNode {
  return {
    ...node,
    key: remap(node.key),
    children: node.children?.map((child) => remapTreeNode(remap, child)),
  };
}

/** 按路径前缀重映射一张 key 索引表；不在改名范围内的 key 原样保留。 */
function remapKeys<T>(
  remap: (path: string) => string,
  record: Record<string, T>,
): Record<string, T> {
  return Object.fromEntries(Object.entries(record).map(([key, value]) => [remap(key), value]));
}

/** 重命名或移动后同步所有会话的文件标签，保留未保存的草稿。 */
export async function renameFile(from: string, to: string): Promise<void> {
  const isWithin = (path: string, parent: string) =>
    path === parent || path.startsWith(`${parent}/`);
  for (const files of Object.values(useFiles.getState().bySession)) {
    const conflict = files.tabs.find(
      (tab) =>
        tab.target.kind === "fs" &&
        !isWithin(tab.target.path, from) &&
        isWithin(tab.target.path, to) &&
        hasFileEdits(tab),
    );
    if (conflict?.target.kind === "fs") {
      throw new Error(t("files.rename_unsaved_destination", { path: conflict.target.path }));
    }
  }
  const result = await rpc.call<FsRenameResult>("fs/rename", { from, to });
  const remapPath = (path: string) =>
    isWithin(path, from) ? result.path + path.slice(from.length) : path;
  const remapKey = (key: string) => (key.startsWith("fs:") ? `fs:${remapPath(key.slice(3))}` : key);
  const reloading: Array<[string, FileTarget]> = [];
  const reloadDirs: Array<[string, string]> = [];
  useFiles.setState((state) => ({
    bySession: Object.fromEntries(
      Object.entries(state.bySession).map(([id, files]) => {
        const renamed = new Map<string, OpenFile>();
        for (const tab of files.tabs) {
          if (tab.target.kind !== "fs") continue;
          const path = remapPath(tab.target.path);
          if (path !== tab.target.path) {
            const target = { ...tab.target, path };
            renamed.set(targetKey(tab.target), { ...tab, target });
            if (tab.loading) reloading.push([id, target]);
          }
        }
        // 在飞的列举按旧路径落地会留下孤儿节点，失效后让 loading 随新 key 重拉。
        for (const key of Object.keys(files.loading)) {
          if (files.loading[key] && isWithin(key, from)) {
            dirSeq.delete(`${id}\n${key}`);
            reloadDirs.push([id, remapPath(key)]);
          }
        }
        const destinations = new Set([...renamed.values()].map((tab) => targetKey(tab.target)));
        const closingReplaced =
          files.closing && destinations.has(files.closing.key) && !renamed.has(files.closing.key);
        return [
          id,
          {
            ...files,
            // 目录改名后 expanded/nodes/loading 里的旧路径 key 永远失效：
            // refreshExpanded 还会对死路径发 fs/list_dir，展开状态也丢了。
            expanded: remapKeys(remapPath, files.expanded),
            nodes: Object.fromEntries(
              Object.entries(files.nodes).map(([key, node]) => [
                remapPath(key),
                remapTreeNode(remapPath, node),
              ]),
            ),
            loading: remapKeys(remapPath, files.loading),
            tabs: files.tabs.flatMap((tab) => {
              const key = targetKey(tab.target);
              const replacement = renamed.get(key);
              return replacement ? [replacement] : destinations.has(key) ? [] : [tab];
            }),
            active: files.active ? remapKey(files.active) : files.active,
            treeSelection: files.treeSelection && {
              ...files.treeSelection,
              key: remapPath(files.treeSelection.key),
            },
            closing: closingReplaced
              ? undefined
              : files.closing
                ? { ...files.closing, key: remapKey(files.closing.key) }
                : files.closing,
          },
        ];
      }),
    ),
  }));
  // 同步面板中的 file/diff 标签路径。
  usePanel.getState().remapFilePaths(remapPath);
  // 改名时在飞的读取按旧 key 落地会被丢弃：仍在加载的改名标签按新路径重读，
  // 否则该标签永远停在 loading。已加载的标签内容不变（改的是路径不是内容），不重读。
  for (const [id, target] of reloading) void loadFileContent(id, target);
  // 同理处理仍在加载的目录：失效在飞列举并重拉，否则 loading 标志永远卡住，
  // 迟到的旧响应还会在旧路径下留下孤儿节点。
  for (const [id, key] of reloadDirs) {
    const cwd = useTranscript.getState().bySession[id]?.info.cwd;
    if (cwd) void loadDir(id, { kind: "workspace", cwd }, key);
  }
}

/** 提交 inline 命名：新建文件/目录或重命名。 */
export async function commitNaming(sessionId: string, root: FileRoot, name: string): Promise<void> {
  const files = session(useFiles.getState(), sessionId);
  const naming = files.naming;
  if (!naming || root.kind !== "workspace") return;
  // 在发请求前消耗这次命名，回车引发的失焦不会再次提交或清掉新的输入框。
  cancelNaming(sessionId);
  const trimmed = name.trim();
  if (!trimmed || (naming.kind === "rename" && trimmed === naming.name)) return;
  try {
    if (naming.kind === "rename" && naming.fromKey) {
      const to = `${parentPath(naming.fromKey)}/${trimmed}`;
      await renameFile(naming.fromKey, to);
      void loadDir(sessionId, root, parentPath(naming.fromKey));
    } else if (naming.kind === "new-dir") {
      await rpc.call("fs/create_dir", { parent: naming.parentKey, name: trimmed });
      void loadDir(sessionId, root, naming.parentKey);
    } else {
      const result = await rpc.call<FsCreateFileResult>("fs/create_file", {
        parent: naming.parentKey,
        name: trimmed,
      });
      await loadDir(sessionId, root, naming.parentKey);
      openFile(sessionId, { kind: "fs", path: result.path });
    }
  } catch (error) {
    toast.error(t("files.op_failed", { error: errorText(error) }));
  }
}

export function askDelete(sessionId: string, key: string, name: string): void {
  patch(sessionId, (files) => ({ ...files, deleting: { key, name } }));
}

export function cancelDelete(sessionId: string): void {
  patch(sessionId, (files) => ({ ...files, deleting: undefined }));
}

/** 删除：移入系统回收站。 */
export async function confirmDelete(sessionId: string, root: FileRoot): Promise<void> {
  const files = session(useFiles.getState(), sessionId);
  const deleting = files.deleting;
  cancelDelete(sessionId);
  if (!deleting) return;
  try {
    await rpc.call("fs/delete", { path: deleting.key });
    if (root.kind === "workspace") void loadDir(sessionId, root, parentPath(deleting.key));
    const under = (path: string) => path === deleting.key || path.startsWith(`${deleting.key}/`);
    // 让在飞的读取失效：迟到的响应不得清掉已删除标记并回填旧内容。
    // 删除的是目录时，子文件标签与在飞列举也一并失效/清缓存，
    // 否则子标签不标已删除、原地新建同名目录还会闪出旧子项。
    patch(sessionId, (files) => {
      for (const tab of files.tabs) {
        if (tab.target.kind === "fs" && under(tab.target.path)) {
          pendingReads.delete(tab.target);
        }
      }
      // loading 记的是请求过的目录（含还没落过 nodes 条目的），
      // 遍历它才不漏掉在飞列举——迟到的响应会把已删目录重建成幽灵节点。
      for (const key of Object.keys(files.loading)) {
        if (under(key)) dirSeq.delete(`${sessionId}\n${key}`);
      }
      return {
        ...files,
        expanded: Object.fromEntries(Object.entries(files.expanded).filter(([key]) => !under(key))),
        nodes: Object.fromEntries(Object.entries(files.nodes).filter(([key]) => !under(key))),
        loading: Object.fromEntries(Object.entries(files.loading).filter(([key]) => !under(key))),
      };
    });
    // 已打开的标签标为已删除状态（留标签，展示错误）；读取可能尚未返回，一并退出 loading。
    patch(sessionId, (files) => ({
      ...files,
      tabs: files.tabs.map((tab) =>
        tab.target.kind === "fs" && under(tab.target.path)
          ? { ...tab, error: t("files.deleted"), loading: false }
          : tab,
      ),
    }));
  } catch (error) {
    toast.error(t("files.delete_failed", { error: errorText(error) }));
  }
}

// ---------- 上传（409 覆盖确认走 AlertDialog） ----------

/** 往 dir 目录上传文件；同名文件转入 uploadConfirm 逐个确认。 */
export async function uploadFiles(
  sessionId: string,
  root: FileRoot,
  dir: string,
  files: File[],
): Promise<void> {
  for (const file of files) {
    try {
      const ok = await uploadFile(`${dir}/${file.name}`, file);
      if (!ok) {
        patch(sessionId, (current) => ({
          ...current,
          uploadConfirm: { dir, files, index: files.indexOf(file), name: file.name },
        }));
        return;
      }
    } catch (error) {
      toast.error(t("files.upload_failed", { name: file.name, error: errorText(error) }));
    }
  }
  if (root.kind === "workspace") void loadDir(sessionId, root, dir);
}

/** 覆盖确认后继续：当前文件 overwrite 重传，然后接着传队列剩下的。 */
export async function confirmUpload(sessionId: string, root: FileRoot): Promise<void> {
  const pending = session(useFiles.getState(), sessionId).uploadConfirm;
  cancelUpload(sessionId);
  if (!pending) return;
  const file = pending.files[pending.index];
  try {
    await uploadFile(`${pending.dir}/${file.name}`, file, true);
  } catch (error) {
    toast.error(t("files.upload_failed", { name: file.name, error: errorText(error) }));
  }
  await uploadFiles(sessionId, root, pending.dir, pending.files.slice(pending.index + 1));
}

export function cancelUpload(sessionId: string): void {
  patch(sessionId, (files) => ({ ...files, uploadConfirm: undefined }));
}

// ---------- 刷新信号：本模块自订阅，不经 transcript 中转 ----------

const refreshTimers = new Map<string, ReturnType<typeof setTimeout>>();
// 窗口失焦期间跳过后台会话刷新，切回对应标签时再按需补刷。
const staleFocusSessions = new Set<string>();

/** 300ms debounce 后重拉已展开目录并检查打开文件的 mtime。 */
function noteRefresh(sessionId: string): void {
  const pending = refreshTimers.get(sessionId);
  if (pending) clearTimeout(pending);
  refreshTimers.set(
    sessionId,
    setTimeout(() => {
      refreshTimers.delete(sessionId);
      const state = session(useFiles.getState(), sessionId);
      const cwd = useTranscript.getState().bySession[sessionId]?.info.cwd;
      if (!state || !cwd) return;
      const root: FileRoot =
        state.root === "workspace" ? { kind: "workspace", cwd } : { kind: "session", sessionId };
      refreshExpanded(sessionId, root);
      noteExternalChange(sessionId);
    }, 300),
  );
}

/** 释放指定会话在 files store 中的目录树缓存、已打开文件正文、刷新定时器与序列号记录。 */
export function dropSessionFiles(sessionId: string): void {
  const timer = refreshTimers.get(sessionId);
  if (timer) {
    clearTimeout(timer);
    refreshTimers.delete(sessionId);
  }
  staleFocusSessions.delete(sessionId);
  const prefix = `${sessionId}\n`;
  for (const [groupKey, group] of pendingDirGroups) {
    if (!groupKey.startsWith(prefix)) continue;
    pendingDirGroups.delete(groupKey);
    for (const entry of group.items.values()) settleWaiters(entry, []);
  }
  for (const key of dirSeq.keys()) {
    if (key.startsWith(prefix)) dirSeq.delete(key);
  }
  useFiles.setState((state) => {
    if (!(sessionId in state.bySession)) return state;
    const { [sessionId]: _, ...rest } = state.bySession;
    return { bySession: rest };
  });
}

registerSessionCleanup(dropSessionFiles);

/** 会话转正时先移交编辑缓冲，再挂载真实会话的面板。旧会话的在途读取由新会话重发。 */
export function migrateDraftFiles(sessionId: string): void {
  const draft = useFiles.getState().bySession["draft-session"];
  if (!draft) return;
  dropSessionFiles("draft-session");
  patch(sessionId, () => ({ ...draft, loading: {} }));
  for (const tab of draft.tabs) {
    const queue = saveQueues.get(tab.target);
    if (queue) queue.sessionId = sessionId;
    if (tab.loading) void loadFileContent(sessionId, tab.target);
  }
}

function isSameOrWithinPath(path: string, root: string): boolean {
  const a = path.replace(/[\\/]+$/, "");
  const b = root.replace(/[\\/]+$/, "");
  return a === b || a.startsWith(`${b}/`) || a.startsWith(`${b}\\`);
}

/** 指定工作树中尚未保存的编辑器文件。原地切分支检查所有会话，新建工作树只检查当前会话。 */
export function dirtyEditorFilesForRepo(
  cwd: string,
  repoRoot?: string | null,
  sessionId?: string,
): string[] {
  const scope = (repoRoot || cwd).replace(/[\\/]+$/, "");
  if (!scope) return [];
  const seen = new Set<string>();
  const dirty: string[] = [];
  const { bySession } = useFiles.getState();
  for (const files of sessionId ? [bySession[sessionId]] : Object.values(bySession)) {
    for (const tab of files?.tabs ?? []) {
      if (!hasFileEdits(tab)) continue;
      if (!isSameOrWithinPath(tab.target.path, scope)) continue;
      if (seen.has(tab.target.path)) continue;
      seen.add(tab.target.path);
      const prefix = `${scope}/`;
      const altPrefix = `${scope}\\`;
      dirty.push(
        tab.target.path.startsWith(prefix) || tab.target.path.startsWith(altPrefix)
          ? tab.target.path.slice(prefix.length)
          : tab.target.path,
      );
    }
  }
  return dirty;
}

/** 只迁移当前会话的文件标签，按新路径重读正文。切换途中产生的草稿保持原路径。 */
export function switchWorktreeFiles(sessionId: string, from: string, to: string): void {
  const files = useFiles.getState().bySession[sessionId];
  const drafts = new Set(files?.tabs.filter(hasFileEdits).map((tab) => tab.target.path));
  const remap = (path: string) =>
    !drafts.has(path) && isSameOrWithinPath(path, from) ? to + path.slice(from.length) : path;
  if (files) {
    for (const dir of Object.keys(files.loading)) {
      if (isSameOrWithinPath(dir, from)) dirSeq.delete(`${sessionId}\n${dir}`);
    }
    const outside = ([key]: [string, unknown]) => !isSameOrWithinPath(key, from);
    patch(sessionId, (current) => ({
      ...current,
      expanded: remapKeys(remap, current.expanded),
      nodes: Object.fromEntries(Object.entries(current.nodes).filter(outside)),
      loading: Object.fromEntries(Object.entries(current.loading).filter(outside)),
      tabs: current.tabs.filter(
        (tab) => tab.target.kind !== "fs" || tab.target.path === remap(tab.target.path),
      ),
      active: current.active?.startsWith("fs:")
        ? `fs:${remap(current.active.slice(3))}`
        : current.active,
      treeSelection: undefined,
      naming: undefined,
      deleting: undefined,
      uploadConfirm: undefined,
    }));
  }
  usePanel.getState().remapFilePaths(remap, sessionId);
}

/** 分支切换后刷新同仓库全部已打开会话的目录树并触发打开文件的 mtime 探测。 */
export function refreshRepoFiles(cwd: string, repoRoot?: string | null): void {
  const scope = repoRoot || cwd;
  if (!scope) return;
  for (const [sessionId, view] of Object.entries(useTranscript.getState().bySession)) {
    const sessionCwd = view?.info.cwd;
    if (!sessionCwd || !isSameOrWithinPath(sessionCwd, scope)) continue;
    const files = session(useFiles.getState(), sessionId);
    if (files.root === "workspace") {
      refreshExpanded(sessionId, { kind: "workspace", cwd: sessionCwd });
    }
    noteExternalChange(sessionId);
  }
}

subscribeSessionUpdate(({ session_id: sessionId, update }) => {
  if (
    update.type === "job_finished" ||
    update.type === "prompt_finished" ||
    update.type === "plan_submitted" ||
    update.type === "plan_updated" ||
    (update.type === "tool_finished" &&
      update.status === "completed" &&
      (update.name === "write" || update.name === "edit") &&
      (update.diff?.files ?? []).some(
        (file) =>
          file.path.startsWith("artifact://widgets/") ||
          file.path.startsWith("artifact://sketches/") ||
          file.path.startsWith("artifact://artifacts/"),
      ))
  ) {
    noteRefresh(sessionId);
  }
});

// 窗口重新获得焦点时仅立即刷新当前激活会话，后台会话标脏待切回时补刷。
window.addEventListener("focus", () => {
  const active = useTabs.getState().active;
  for (const sessionId of Object.keys(useFiles.getState().bySession)) {
    if (sessionId === active) {
      staleFocusSessions.delete(sessionId);
      noteRefresh(sessionId);
    } else {
      staleFocusSessions.add(sessionId);
    }
  }
});

useTabs.subscribe((state, prev) => {
  const active = state.active;
  if (!active || active === prev.active || !staleFocusSessions.delete(active)) return;
  if (active in useFiles.getState().bySession) noteRefresh(active);
});

// Ctrl/Cmd+S 全局保存：只在检查面板当前聚焦组激活的是可写且有未保存修改的 fs 文件时接管。
window.addEventListener("keydown", (event) => {
  if (event.defaultPrevented) return;
  if (!(event.ctrlKey || event.metaKey) || event.key !== "s") return;
  const sessionId = useTabs.getState().active ?? "draft-session";
  const panel = selectSessionPanel(usePanel.getState(), sessionId);
  if (!panel.open) return;
  const active = getActiveTab(panel);
  if (active?.ref.kind !== "file" || active.ref.target.kind !== "fs") return;
  const key = targetKey(active.ref.target);
  if (!isFileDirty(sessionId, key)) return;
  event.preventDefault();
  void saveFile(sessionId, key);
});
