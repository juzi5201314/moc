// 文件树：按需加载、虚拟滚动、键盘导航、树级共享右键菜单、inline 命名、拖拽移动与外部拖入上传。
// 会话空间顶层展示面向用户的 Plans/Artifacts/Widgets/Sketches/Images/Skills，内部运行空间默认收于 Internal 分组。

import { observeElementRect, useVirtualizer } from "@tanstack/react-virtual";
import { ChevronRightIcon, CodeXmlIcon, ListChecksIcon, PencilIcon } from "lucide-react";
import {
  type DragEvent,
  type KeyboardEvent,
  type MouseEvent,
  memo,
  type Ref,
  type RefObject,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { artifactKindOf, resolveArtifactTitle } from "@/lib/artifacts";
import { FileTypeIcon } from "@/lib/file-icon";
import { fileName, joinChildPath } from "@/lib/file-target";
import { type MsgKey, useT } from "@/lib/i18n";
import { appendComposerReference } from "@/lib/session-artifacts";
import { cn } from "@/lib/utils";
import { rawFileUrl } from "@/lib/web-api";
import {
  askDelete,
  cancelDelete,
  cancelNaming,
  cancelUpload,
  commitNaming,
  confirmDelete,
  confirmUpload,
  type FileRoot,
  loadDir,
  openFile,
  parentPath,
  refreshExpanded,
  renameFile,
  selectTreeNode,
  startNaming,
  type TreeNode,
  toggleDir,
  uploadFiles,
  useFiles,
} from "@/store/files";
import { useLayout } from "@/store/layout";
import { openTerminal } from "@/store/terminal";
import { useTranscript } from "@/store/transcript";

const ROW_HEIGHT = 28;
/** Internal 分组头高度：pt-2 (8px) + border-t (1px) + pt-1.5 (6px) + h-7 (28px)。 */
const INTERNAL_HEADER_HEIGHT = 43;
const VIRTUAL_OVERSCAN = 8;
const FALLBACK_VIEWPORT_HEIGHT = 480;

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

const NS_LABEL: Record<string, MsgKey> = {
  "local://": "ft.ns_plan",
  "artifact://artifacts": "ft.ns_artifacts",
  "artifact://widgets": "ft.ns_widgets",
  "artifact://sketches": "ft.ns_sketches",
  "artifact://images": "ft.ns_images",
  "artifact://outputs": "ft.ns_outputs",
  "artifact://jobs": "ft.ns_jobs",
  "artifact://browser": "ft.ns_browser",
  "history://": "ft.ns_history",
  "skill://": "ft.ns_skill",
  "tool://": "ft.ns_tool",
};

/** 面向模型或调试的内部运行空间：会话树默认折叠到 Internal 分组下，减少对普通用户的干扰。 */
const INTERNAL_NS = new Set([
  "artifact://outputs",
  "artifact://jobs",
  "artifact://browser",
  "history://",
  "tool://",
]);

/** 面向虚拟滚动的扁平可见项判别联合。 */
type VirtualRow =
  | { kind: "naming"; key: string; parentKey: string; depth: number; root: boolean }
  | { kind: "node"; key: string; node: TreeNode; depth: number }
  | { kind: "dir-error"; key: string; message: string }
  | { kind: "internal-header"; key: "__internal_header__" };

type RowProps = {
  sessionId: string;
  fileRoot: FileRoot;
  node: TreeNode;
  depth: number;
  changed: boolean;
  selected: boolean;
  sessionRoot: boolean;
  open: boolean;
  isRenaming: boolean;
  draggable: boolean;
  rowRef?: Ref<HTMLDivElement>;
  onRowClick: (node: TreeNode) => void;
  onRowDoubleClick: (node: TreeNode) => void;
  onRowContextMenu: (node: TreeNode) => void;
  onRowDragStart: (event: DragEvent<HTMLDivElement>, node: TreeNode) => void;
  onRowDragOver: (event: DragEvent<HTMLDivElement>, node: TreeNode) => void;
  onRowDrop: (event: DragEvent<HTMLDivElement>, node: TreeNode) => void;
};

/** 每级 12px 缩进 + 极淡引导线；按显式 props 记忆化，切换选中仅重渲染受影响的两行。 */
const Row = memo(function Row({
  sessionId,
  fileRoot,
  node,
  depth,
  changed,
  selected,
  sessionRoot,
  open,
  isRenaming,
  draggable,
  rowRef,
  onRowClick,
  onRowDoubleClick,
  onRowContextMenu,
  onRowDragStart,
  onRowDragOver,
  onRowDrop,
}: RowProps) {
  const t = useT();
  const isDir = node.kind === "dir";
  const isNsRoot = sessionRoot && depth === 0;
  const isInternalNs = isNsRoot && INTERNAL_NS.has(node.key);
  const nsKey = isNsRoot ? NS_LABEL[node.key] : undefined;
  const artifactKind = !isDir && sessionRoot ? artifactKindOf(node.key) : null;
  const label = nsKey
    ? t(nsKey)
    : artifactKind
      ? resolveArtifactTitle({
          uri: node.key,
          name: node.name,
          kind: artifactKind,
          backendTitle: node.title,
        })
      : node.name;

  return (
    // biome-ignore lint/a11y/useFocusableInteractive lint/a11y/useKeyWithClickEvents: 键盘导航在树容器上集中处理，行不单独聚焦
    <div
      role="treeitem"
      ref={rowRef}
      aria-selected={selected}
      aria-expanded={isDir ? open : undefined}
      className={cn(
        "group/row mx-2 flex h-7 cursor-default items-center gap-2 rounded-md pr-2.5 text-ui text-foreground/85 transition-colors hover:bg-surface-hover hover:text-foreground",
        selected && "bg-accent text-foreground hover:bg-accent",
      )}
      style={{ paddingLeft: 6 + depth * 12 }}
      data-key={node.key}
      onClick={() => onRowClick(node)}
      onDoubleClick={() => onRowDoubleClick(node)}
      onContextMenu={() => onRowContextMenu(node)}
      draggable={draggable}
      onDragStart={(event) => onRowDragStart(event, node)}
      onDragOver={(event) => onRowDragOver(event, node)}
      onDrop={(event) => onRowDrop(event, node)}
    >
      {isDir ? (
        <ChevronRightIcon
          className={cn(
            "size-3.5 shrink-0 text-text-tertiary transition-transform duration-150 ease-[var(--ease-out-expo)]",
            open && "rotate-90",
          )}
        />
      ) : (
        <span className="w-3.5 shrink-0" />
      )}
      {!isDir &&
        (artifactKind === "widget" ? (
          <CodeXmlIcon className="size-3.5 shrink-0 text-muted-foreground" />
        ) : artifactKind === "sketch" ? (
          <PencilIcon className="size-3.5 shrink-0 text-muted-foreground" />
        ) : artifactKind === "plan" ? (
          <ListChecksIcon className="size-3.5 shrink-0 text-muted-foreground" />
        ) : (
          <FileTypeIcon name={node.name} />
        ))}
      {isRenaming ? (
        <NamingInput
          sessionId={sessionId}
          fileRoot={fileRoot}
          initial={node.name}
          nodeKey={node.key}
        />
      ) : (
        <span
          className="min-w-0 flex-1 truncate"
          title={isNsRoot ? node.key : artifactKind ? label : undefined}
        >
          {label}
        </span>
      )}
      {isInternalNs && (
        <span className="shrink-0 font-mono text-2xs text-text-tertiary">{node.key}</span>
      )}
      {node.description && !isNsRoot && (
        <span className="min-w-0 shrink truncate text-2xs text-text-tertiary">
          {node.description}
        </span>
      )}
      {changed && <span className="size-1.5 shrink-0 rounded-full bg-brand" />}
    </div>
  );
});

/** inline 命名输入：Enter 提交，Esc 取消。 */
function NamingInput({
  sessionId,
  fileRoot,
  initial,
  nodeKey,
}: {
  sessionId: string;
  fileRoot: FileRoot;
  initial: string;
  nodeKey: string;
}) {
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => {
    ref.current?.focus();
    ref.current?.select();
  }, []);
  return (
    <input
      ref={ref}
      defaultValue={initial}
      onClick={(event) => event.stopPropagation()}
      onDoubleClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.nativeEvent.isComposing) return;
        if (event.key === "Enter") {
          event.preventDefault();
          void commitNaming(sessionId, fileRoot, event.currentTarget.value);
        } else if (event.key === "Escape") {
          event.preventDefault();
          cancelNaming(sessionId);
        }
      }}
      onBlur={(event) => void commitNaming(sessionId, fileRoot, event.currentTarget.value)}
      className="min-w-0 flex-1 bg-transparent text-ui text-foreground outline-none"
      data-parent={nodeKey}
    />
  );
}

function dirFor(node: TreeNode): string {
  return node.kind === "dir" ? node.key : parentPath(node.key);
}

/** 树级单一共享右键菜单内容：仅在用户右键命中节点后按需渲染。 */
const TreeContextMenu = memo(function TreeContextMenu({
  node,
  root,
  sessionId,
  workspaceCwd,
  onSelectFileRef,
}: {
  node: TreeNode | null;
  root: "workspace" | "session";
  sessionId: string;
  workspaceCwd: string;
  onSelectFileRef: RefObject<(() => void) | undefined>;
}) {
  const t = useT();
  if (!node) return null;

  const quote = (targetNode: TreeNode) => {
    const target = targetOf(targetNode);
    const ref =
      target.kind === "fs"
        ? `@${workspaceCwd && target.path.startsWith(workspaceCwd) ? target.path.slice(workspaceCwd.length + 1) : target.path}`
        : target.uri;
    appendComposerReference(sessionId, ref);
  };

  const copy = (text: string) => void navigator.clipboard.writeText(text);

  if (root === "session") {
    return (
      <ContextMenuContent>
        {node.kind === "file" && (
          <>
            <ContextMenuItem
              onSelect={() => {
                openFile(sessionId, targetOf(node), { pin: true });
                onSelectFileRef.current?.();
              }}
            >
              {t("wsp.open")}
            </ContextMenuItem>
            <ContextMenuItem onSelect={() => quote(node)}>{t("ft.quote")}</ContextMenuItem>
          </>
        )}
        <ContextMenuItem onSelect={() => copy(node.key)}>{t("ft.copy_uri")}</ContextMenuItem>
      </ContextMenuContent>
    );
  }

  return (
    <ContextMenuContent>
      <ContextMenuItem
        onSelect={() => {
          openFile(sessionId, targetOf(node), { pin: true });
          onSelectFileRef.current?.();
        }}
      >
        {t("wsp.open")}
      </ContextMenuItem>
      <ContextMenuItem onSelect={() => void openTerminal(dirFor(node), sessionId)}>
        {t("ft.open_terminal")}
      </ContextMenuItem>
      <ContextMenuItem onSelect={() => quote(node)}>{t("ft.quote")}</ContextMenuItem>
      <ContextMenuSeparator />
      <ContextMenuItem onSelect={() => copy(node.key)}>{t("sb.copy_path")}</ContextMenuItem>
      <ContextMenuItem
        onSelect={() =>
          copy(
            workspaceCwd && node.key.startsWith(workspaceCwd)
              ? node.key.slice(workspaceCwd.length + 1)
              : node.key,
          )
        }
      >
        {t("ft.copy_rel")}
      </ContextMenuItem>
      {node.kind === "file" && (
        <ContextMenuItem onSelect={() => window.open(downloadUrl(node.key), "_blank")}>
          {t("fe.download")}
        </ContextMenuItem>
      )}
      <ContextMenuSeparator />
      <ContextMenuItem
        onSelect={() =>
          startNaming(sessionId, {
            parentKey: dirFor(node),
            name: node.name,
            kind: "rename",
            fromKey: node.key,
          })
        }
      >
        {t("ft.rename")}
      </ContextMenuItem>
      {node.kind === "dir" && (
        <>
          <ContextMenuItem
            onSelect={() =>
              startNaming(sessionId, { parentKey: node.key, name: "", kind: "new-file" })
            }
          >
            {t("ft.new_file")}
          </ContextMenuItem>
          <ContextMenuItem
            onSelect={() =>
              startNaming(sessionId, { parentKey: node.key, name: "", kind: "new-dir" })
            }
          >
            {t("ft.new_dir")}
          </ContextMenuItem>
        </>
      )}
      <ContextMenuSeparator />
      <ContextMenuItem
        className="text-destructive"
        onSelect={() => askDelete(sessionId, node.key, node.name)}
      >
        {t("common.delete")}
      </ContextMenuItem>
    </ContextMenuContent>
  );
});

export function FileTree({
  sessionId,
  workspaceRoot,
  onSelectFile,
  scrollRef,
}: {
  sessionId: string;
  workspaceRoot: FileRoot | null;
  /** 选中打开文件后的回调（窄面板浮层 Explorer 自动收起）。 */
  onSelectFile?: () => void;
  /** 外层滚动容器引用，供虚拟滚动器监听视口高度与滚动位置。 */
  scrollRef?: RefObject<HTMLDivElement | null>;
}) {
  const t = useT();
  // 按字段拆分订阅，避免编辑器草稿/标签变更触发文件树重渲染。
  const root = useFiles((state) => state.bySession[sessionId]?.root ?? "workspace");
  const expanded = useFiles((state) => state.bySession[sessionId]?.expanded);
  const nodes = useFiles((state) => state.bySession[sessionId]?.nodes);
  const naming = useFiles((state) => state.bySession[sessionId]?.naming);
  const selection = useFiles((state) => state.bySession[sessionId]?.treeSelection);
  const workspaceCwd = workspaceRoot?.kind === "workspace" ? workspaceRoot.cwd : "";
  const rootKey = root === "workspace" ? workspaceCwd : "";
  const loadingRoot = useFiles((state) => Boolean(state.bySession[sessionId]?.loading[rootKey]));

  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const changed = useMemo(() => {
    const set = new Set<string>();
    for (const record of diffs ?? []) for (const file of record.diff.files) set.add(file.path);
    return set;
  }, [diffs]);

  const fileRoot = useMemo<FileRoot>(
    () =>
      root === "workspace"
        ? { kind: "workspace", cwd: workspaceCwd }
        : { kind: "session", sessionId },
    [root, workspaceCwd, sessionId],
  );

  const showHidden = useLayout((state) => root === "workspace" && state.filesShowHidden);
  // 切根或切换隐藏文件设置后重新加载可见目录。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 监听隐藏文件设置，loadDir 从 store 读
  useEffect(() => {
    if (fileRoot.kind === "session" || fileRoot.cwd) refreshExpanded(sessionId, fileRoot);
  }, [sessionId, fileRoot, showHidden]);

  const tree = nodes?.[rootKey];
  const selected = selection?.key;
  const setSelected = useCallback((key: string) => selectTreeNode(sessionId, key), [sessionId]);
  const [showInternal, setShowInternal] = useState(false);
  const [menuNode, setMenuNode] = useState<TreeNode | null>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const contextRowHitRef = useRef(false);
  const onSelectFileRef = useRef(onSelectFile);
  onSelectFileRef.current = onSelectFile;

  useLayoutEffect(() => {
    if (!selection?.reveal || root !== "session") return;
    for (const ns of INTERNAL_NS) {
      if (selection.key === ns || selection.key.startsWith(ns.endsWith("://") ? ns : `${ns}/`)) {
        setShowInternal(true);
        break;
      }
    }
  }, [selection, root]);

  // 目录按需加载，等目标行真正挂载后再滚动；只在外部定位时把焦点交给树。
  const selectedRow = useCallback(
    (row: HTMLDivElement | null) => {
      if (!row || !selection) return;
      if (selection.reveal) {
        row.closest<HTMLElement>('[role="tree"]')?.focus({ preventScroll: true });
        selectTreeNode(sessionId, selection.key);
      } else {
        row.scrollIntoView?.({ block: "nearest" });
      }
    },
    [sessionId, selection],
  );

  const { primaryNodes, internalNodes } = useMemo(() => {
    const all = tree?.children ?? [];
    if (root !== "session") return { primaryNodes: all, internalNodes: [] as TreeNode[] };
    const primary: TreeNode[] = [];
    const internal: TreeNode[] = [];
    for (const node of all) {
      if (INTERNAL_NS.has(node.key)) internal.push(node);
      else primary.push(node);
    }
    return { primaryNodes: primary, internalNodes: internal };
  }, [tree?.children, root]);

  /** 面向虚拟滚动与键盘导航的统一扁平可见行序列。 */
  const { virtualRows, flatNodes } = useMemo(() => {
    const rows: VirtualRow[] = [];
    const navNodes: { node: TreeNode; depth: number; rowIndex: number }[] = [];

    // 根目录级新建：根本身不在 children 列表里，命名输入补在树顶。
    if (naming && naming.kind !== "rename" && naming.parentKey === rootKey) {
      rows.push({
        kind: "naming",
        key: "__naming_root__",
        parentKey: rootKey,
        depth: -1,
        root: true,
      });
    }

    const walk = (list: TreeNode[] | undefined, depth: number) => {
      for (const node of list ?? []) {
        const rowIndex = rows.length;
        rows.push({ kind: "node", key: node.key, node, depth });
        navNodes.push({ node, depth, rowIndex });

        if (naming && naming.kind !== "rename" && naming.parentKey === node.key) {
          rows.push({
            kind: "naming",
            key: `__naming__:${node.key}`,
            parentKey: node.key,
            depth,
            root: false,
          });
        }

        if (node.kind === "dir" && expanded?.[node.key]) {
          const cached = nodes?.[node.key];
          if (cached?.error) {
            rows.push({
              kind: "dir-error",
              key: `__error__:${node.key}`,
              message: cached.error,
            });
          }
          walk(cached?.children, depth + 1);
        }
      }
    };

    walk(primaryNodes, 0);
    if (internalNodes.length > 0) {
      rows.push({ kind: "internal-header", key: "__internal_header__" });
      if (showInternal) walk(internalNodes, 0);
    }

    return { virtualRows: rows, flatNodes: navNodes };
  }, [primaryNodes, internalNodes, showInternal, expanded, nodes, naming, rootKey]);

  const virtualizer = useVirtualizer({
    count: virtualRows.length,
    getScrollElement: () =>
      scrollRef?.current ?? containerRef.current?.parentElement ?? containerRef.current,
    estimateSize: (index) =>
      virtualRows[index]?.kind === "internal-header" ? INTERNAL_HEADER_HEIGHT : ROW_HEIGHT,
    getItemKey: (index) => virtualRows[index]?.key ?? index,
    overscan: VIRTUAL_OVERSCAN,
    // jsdom 与尚未完成布局的容器都测得 0 高，此时 range=null 一行不挂；
    // 0 高时先给默认视口高度，真实尺寸到达后即被覆盖。
    observeElementRect: (instance, cb) =>
      observeElementRect(instance, (rect) =>
        cb(rect.height === 0 ? { ...rect, height: FALLBACK_VIEWPORT_HEIGHT } : rect),
      ),
  });

  // 外部定位请求若落在虚拟窗口之外，先滚入可视区以触发目标行挂载与聚焦。
  useLayoutEffect(() => {
    if (!selection?.reveal) return;
    const target = flatNodes.find((item) => item.node.key === selection.key);
    if (target) virtualizer.scrollToIndex(target.rowIndex, { align: "auto" });
  }, [selection, flatNodes, virtualizer]);

  const commitMove = useCallback(
    async (from: string, to: string) => {
      try {
        await renameFile(from, to);
        void loadDir(sessionId, fileRoot, parentPath(from));
        void loadDir(sessionId, fileRoot, parentPath(to));
      } catch (error) {
        toast.error(t("ft.move_failed", { error: errorText(error) }));
      }
    },
    [sessionId, fileRoot, t],
  );

  const uploadDropped = useCallback(
    (dir: string, list: FileList) => void uploadFiles(sessionId, fileRoot, dir, [...list]),
    [sessionId, fileRoot],
  );

  const onRowClick = useCallback(
    (node: TreeNode) => {
      setSelected(node.key);
      if (node.kind === "dir") toggleDir(sessionId, fileRoot, node);
      else {
        openFile(sessionId, targetOf(node));
        onSelectFileRef.current?.();
      }
    },
    [sessionId, fileRoot, setSelected],
  );

  const onRowDoubleClick = useCallback(
    (node: TreeNode) => {
      if (node.kind === "file") {
        openFile(sessionId, targetOf(node), { pin: true });
        onSelectFileRef.current?.();
      }
    },
    [sessionId],
  );

  const onRowContextMenu = useCallback((node: TreeNode) => {
    contextRowHitRef.current = true;
    setMenuNode(node);
  }, []);

  const onTreeContextMenu = useCallback((event: MouseEvent<HTMLDivElement>) => {
    if (contextRowHitRef.current) {
      contextRowHitRef.current = false;
      return;
    }
    // 非节点区域右键不打开空菜单或残留菜单。
    event.preventDefault();
    setMenuNode(null);
  }, []);

  const onRowDragStart = useCallback((event: DragEvent<HTMLDivElement>, node: TreeNode) => {
    event.dataTransfer.setData("moc/tree-key", node.key);
  }, []);

  // 拖拽移动：树内行拖到目录 → fs/rename；外部文件拖入 → 上传。
  const onRowDragOver = useCallback((event: DragEvent<HTMLDivElement>, node: TreeNode) => {
    if (node.kind !== "dir") return;
    if (
      event.dataTransfer.types.includes("Files") ||
      event.dataTransfer.types.includes("moc/tree-key")
    ) {
      event.preventDefault();
    }
  }, []);

  const onRowDrop = useCallback(
    (event: DragEvent<HTMLDivElement>, node: TreeNode) => {
      event.preventDefault();
      event.stopPropagation();
      if (root !== "workspace" || !workspaceRoot) return;
      const key = event.dataTransfer.getData("moc/tree-key");
      if (key) {
        if (node.kind === "dir") void commitMove(key, joinChildPath(node.key, fileName(key)));
        return;
      }
      if (event.dataTransfer.files.length) uploadDropped(dirFor(node), event.dataTransfer.files);
    },
    [root, workspaceRoot, commitMove, uploadDropped],
  );

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = flatNodes.findIndex((row) => row.node.key === selected);
    const move = (next: number) => {
      const row = flatNodes[next];
      if (!row) return;
      setSelected(row.node.key);
      virtualizer.scrollToIndex(row.rowIndex, { align: "auto" });
    };
    switch (event.key) {
      case "ArrowDown":
        move(Math.min(flatNodes.length - 1, index + 1));
        break;
      case "ArrowUp":
        move(Math.max(0, index - 1));
        break;
      case "ArrowRight": {
        const row = flatNodes[index];
        if (row?.node.kind === "dir") toggleDir(sessionId, fileRoot, row.node, true);
        break;
      }
      case "ArrowLeft": {
        const row = flatNodes[index];
        if (!row) break;
        if (row.node.kind === "dir" && expanded?.[row.node.key]) {
          toggleDir(sessionId, fileRoot, row.node, false);
        } else if (row.depth > 0) {
          const parent = flatNodes
            .slice(0, index)
            .reverse()
            .find((item) => item.depth === row.depth - 1);
          if (parent) {
            setSelected(parent.node.key);
            virtualizer.scrollToIndex(parent.rowIndex, { align: "auto" });
          }
        }
        break;
      }
      case "Enter": {
        const row = flatNodes[index];
        if (!row) break;
        if (row.node.kind === "dir") toggleDir(sessionId, fileRoot, row.node);
        else {
          openFile(sessionId, targetOf(row.node), { pin: true });
          onSelectFileRef.current?.();
        }
        break;
      }
      case "F2": {
        const row = flatNodes[index];
        if (row && root === "workspace") {
          startNaming(sessionId, {
            parentKey: dirFor(row.node),
            name: row.node.name,
            kind: "rename",
            fromKey: row.node.key,
          });
        }
        break;
      }
      case "Delete": {
        const row = flatNodes[index];
        if (row && root === "workspace") askDelete(sessionId, row.node.key, row.node.name);
        break;
      }
      default:
        return;
    }
    event.preventDefault();
  };

  const sessionRoot = root === "session";
  const draggable = root === "workspace";
  const virtualItems = virtualizer.getVirtualItems();

  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div
          ref={containerRef}
          role="tree"
          tabIndex={0}
          onKeyDown={onKeyDown}
          onContextMenu={onTreeContextMenu}
          onDragOver={(event) => {
            if (event.dataTransfer.types.includes("Files")) event.preventDefault();
          }}
          onDrop={(event) => {
            if (
              root === "workspace" &&
              workspaceRoot &&
              event.dataTransfer.types.includes("Files")
            ) {
              event.preventDefault();
              event.stopPropagation();
              if (!event.dataTransfer.types.includes("moc/tree-key"))
                uploadDropped(workspaceCwd, event.dataTransfer.files);
            }
          }}
          className="min-h-full py-1 outline-none"
        >
          {loadingRoot && !tree ? (
            <p className="px-4 py-6 text-xs text-text-tertiary">{t("ft.reading")}</p>
          ) : tree?.error ? (
            <p className="px-4 py-6 text-xs text-destructive">{tree.error}</p>
          ) : (
            <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
              {virtualItems.map((virtualItem) => {
                const row = virtualRows[virtualItem.index];
                if (!row) return null;
                const isSelected = row.kind === "node" && selected === row.node.key;
                const isRenaming =
                  row.kind === "node" &&
                  naming?.kind === "rename" &&
                  naming.fromKey === row.node.key;
                return (
                  <div
                    key={row.key}
                    style={{
                      position: "absolute",
                      top: 0,
                      left: 0,
                      width: "100%",
                      height: virtualItem.size,
                      transform: `translateY(${virtualItem.start}px)`,
                    }}
                  >
                    {row.kind === "node" ? (
                      <Row
                        sessionId={sessionId}
                        fileRoot={fileRoot}
                        node={row.node}
                        depth={row.depth}
                        changed={changed.has(row.node.key)}
                        selected={isSelected}
                        sessionRoot={sessionRoot}
                        open={Boolean(expanded?.[row.node.key])}
                        isRenaming={isRenaming}
                        draggable={draggable && !isRenaming}
                        rowRef={isSelected ? selectedRow : undefined}
                        onRowClick={onRowClick}
                        onRowDoubleClick={onRowDoubleClick}
                        onRowContextMenu={onRowContextMenu}
                        onRowDragStart={onRowDragStart}
                        onRowDragOver={onRowDragOver}
                        onRowDrop={onRowDrop}
                      />
                    ) : row.kind === "naming" ? (
                      <div
                        className="flex h-7 items-center pr-2"
                        style={{ paddingLeft: row.root ? 8 : 8 + (row.depth + 1) * 12 }}
                      >
                        <span className="w-3.5 shrink-0" />
                        <NamingInput
                          sessionId={sessionId}
                          fileRoot={fileRoot}
                          initial=""
                          nodeKey={row.parentKey}
                        />
                      </div>
                    ) : row.kind === "dir-error" ? (
                      <p
                        className="flex h-7 items-center truncate px-8 text-xs text-destructive"
                        title={row.message}
                      >
                        {row.message}
                      </p>
                    ) : (
                      <div className="pt-2">
                        <div className="border-t border-border-subtle pt-1.5">
                          <button
                            type="button"
                            onClick={() => setShowInternal((open) => !open)}
                            aria-expanded={showInternal}
                            className="mx-2 flex h-7 w-[calc(100%-1rem)] items-center gap-1.5 rounded-md px-1.5 text-2xs font-medium text-text-tertiary transition-colors hover:bg-surface-hover hover:text-muted-foreground"
                          >
                            <ChevronRightIcon
                              className={cn(
                                "size-3 shrink-0 transition-transform duration-150 ease-[var(--ease-out-expo)]",
                                showInternal && "rotate-90",
                              )}
                            />
                            <span>{t("ft.internal_group")}</span>
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
          <DeleteDialog sessionId={sessionId} fileRoot={fileRoot} />
          <UploadDialog sessionId={sessionId} fileRoot={fileRoot} />
        </div>
      </ContextMenuTrigger>
      <TreeContextMenu
        node={menuNode}
        root={root}
        sessionId={sessionId}
        workspaceCwd={workspaceCwd}
        onSelectFileRef={onSelectFileRef}
      />
    </ContextMenu>
  );
}

function targetOf(node: TreeNode) {
  return node.key.includes("://")
    ? { kind: "resource" as const, uri: node.key }
    : { kind: "fs" as const, path: node.key };
}

function downloadUrl(path: string): string {
  return rawFileUrl(path, true);
}

function UploadDialog({ sessionId, fileRoot }: { sessionId: string; fileRoot: FileRoot }) {
  const t = useT();
  const pending = useFiles((state) => state.bySession[sessionId]?.uploadConfirm);
  return (
    <AlertDialog
      open={pending !== undefined}
      onOpenChange={(open) => !open && cancelUpload(sessionId)}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("ft.overwrite_q", { name: pending?.name ?? "" })}</AlertDialogTitle>
          <AlertDialogDescription>{t("ft.overwrite_desc")}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction onClick={() => void confirmUpload(sessionId, fileRoot)}>
            {t("ft.overwrite_ok")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function DeleteDialog({ sessionId, fileRoot }: { sessionId: string; fileRoot: FileRoot }) {
  const t = useT();
  const deleting = useFiles((state) => state.bySession[sessionId]?.deleting);
  return (
    <AlertDialog
      open={deleting !== undefined}
      onOpenChange={(open) => !open && cancelDelete(sessionId)}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("ft.delete_q", { name: deleting?.name ?? "" })}</AlertDialogTitle>
          <AlertDialogDescription>{t("ft.delete_desc")}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction onClick={() => void confirmDelete(sessionId, fileRoot)}>
            {t("ft.delete_ok")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
