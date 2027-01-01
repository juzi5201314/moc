// 文件树：按需加载、键盘导航、右键菜单、inline 命名、拖拽移动与外部拖入上传。
// 会话空间顶层展示面向用户的 Plans/Artifacts/Widgets/Sketches/Images/Skills，内部运行空间默认收于 Internal 分组。

import { ChevronRightIcon, CodeXmlIcon, ListChecksIcon, PencilIcon } from "lucide-react";
import {
  type DragEvent,
  type KeyboardEvent,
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

/** 每级 12px 缩进 + 极淡引导线。 */
function Row({
  node,
  depth,
  changed,
  sessionRoot,
  open,
  selected,
  ref,
  children,
}: {
  node: TreeNode;
  depth: number;
  changed: boolean;
  open: boolean;
  selected: boolean;
  ref?: React.Ref<HTMLDivElement>;
  sessionRoot: boolean;
  children?: React.ReactNode;
}) {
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
    // biome-ignore lint/a11y/useFocusableInteractive: 键盘导航在树容器上集中处理，行不单独聚焦
    <div
      role="treeitem"
      ref={ref}
      aria-selected={selected}
      aria-expanded={isDir ? open : undefined}
      className={cn(
        "group/row mx-2 flex h-7 cursor-default items-center gap-2 rounded-md pr-2.5 text-ui text-foreground/85 transition-colors hover:bg-surface-hover hover:text-foreground",
        selected && "bg-accent text-foreground hover:bg-accent",
      )}
      style={{ paddingLeft: 6 + depth * 12 }}
      data-key={node.key}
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
      {children ?? (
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
}

/** inline 命名输入：Enter 提交，Esc 取消。 */
function NamingInput({
  initial,
  sessionId,
  fileRoot,
}: {
  initial: string;
  sessionId: string;
  fileRoot: FileRoot;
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
    />
  );
}

export function FileTree({
  sessionId,
  workspaceRoot,
  onSelectFile,
}: {
  sessionId: string;
  workspaceRoot: FileRoot | null;
  /** 选中打开文件后的回调（窄面板浮层 Explorer 自动收起）。 */
  onSelectFile?: () => void;
}) {
  const t = useT();
  const files = useFiles((state) => state.bySession[sessionId]);
  const root = files?.root ?? "workspace";
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const changed = useMemo(() => {
    const set = new Set<string>();
    for (const record of diffs ?? []) for (const file of record.diff.files) set.add(file.path);
    return set;
  }, [diffs]);
  const workspaceCwd = workspaceRoot?.kind === "workspace" ? workspaceRoot.cwd : "";
  const fileRoot = useMemo<FileRoot>(
    () =>
      root === "workspace"
        ? { kind: "workspace", cwd: workspaceCwd }
        : { kind: "session", sessionId },
    [root, workspaceCwd, sessionId],
  );

  const showHidden = useLayout((state) => root === "workspace" && state.filesShowHidden);
  // 切根或切换隐藏文件设置后重新加载可见目录。
  const rootKey = root === "workspace" ? workspaceCwd : "";
  // biome-ignore lint/correctness/useExhaustiveDependencies: 监听隐藏文件设置，loadDir 从 store 读
  useEffect(() => {
    if (fileRoot.kind === "session" || fileRoot.cwd) refreshExpanded(sessionId, fileRoot);
  }, [sessionId, fileRoot, showHidden]);

  const tree = files?.nodes[rootKey];
  const selection = files?.treeSelection;
  const selected = selection?.key;
  const setSelected = (key: string) => selectTreeNode(sessionId, key);
  const [showInternal, setShowInternal] = useState(false);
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
        row.scrollIntoView({ block: "nearest" });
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

  /** 子项一律从 nodes 缓存按 key 取（loadDir 换新节点对象，旧 children 数组里是过期引用）。 */
  const kidsOf = (node: TreeNode) => files?.nodes[node.key]?.children;

  /** 可见行的扁平序列（展开的深度优先），供键盘导航。 */
  const flat = useMemo(() => {
    const rows: { node: TreeNode; depth: number }[] = [];
    const walk = (nodes: TreeNode[] | undefined, depth: number) => {
      for (const node of nodes ?? []) {
        rows.push({ node, depth });
        if (node.kind === "dir" && files?.expanded[node.key]) {
          walk(files?.nodes[node.key]?.children, depth + 1);
        }
      }
    };
    walk(primaryNodes, 0);
    if (showInternal) walk(internalNodes, 0);
    return rows;
  }, [primaryNodes, internalNodes, showInternal, files?.expanded, files?.nodes]);

  const dirFor = (node: TreeNode) => (node.kind === "dir" ? node.key : parentPath(node.key));

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = flat.findIndex((row) => row.node.key === selected);
    const move = (next: number) => {
      const row = flat[next];
      if (row) setSelected(row.node.key);
    };
    switch (event.key) {
      case "ArrowDown":
        move(Math.min(flat.length - 1, index + 1));
        break;
      case "ArrowUp":
        move(Math.max(0, index - 1));
        break;
      case "ArrowRight": {
        const row = flat[index];
        if (row?.node.kind === "dir") toggleDir(sessionId, fileRoot, row.node, true);
        break;
      }
      case "ArrowLeft": {
        const row = flat[index];
        if (!row) break;
        if (row.node.kind === "dir" && files?.expanded[row.node.key]) {
          toggleDir(sessionId, fileRoot, row.node, false);
        } else if (row.depth > 0) {
          const parent = flat
            .slice(0, index)
            .reverse()
            .find((item) => item.depth === row.depth - 1);
          if (parent) setSelected(parent.node.key);
        }
        break;
      }
      case "Enter": {
        const row = flat[index];
        if (!row) break;
        if (row.node.kind === "dir") toggleDir(sessionId, fileRoot, row.node);
        else {
          openFile(sessionId, targetOf(row.node), { pin: true });
          onSelectFile?.();
        }
        break;
      }
      case "F2": {
        const row = flat[index];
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
        const row = flat[index];
        if (row && root === "workspace") askDelete(sessionId, row.node.key, row.node.name);
        break;
      }
      default:
        return;
    }
    event.preventDefault();
  };

  // 拖拽移动：树内行拖到目录 → fs/rename；外部文件拖入 → 上传。
  const onDragOver = (event: DragEvent, node: TreeNode) => {
    if (node.kind !== "dir") return;
    if (
      event.dataTransfer.types.includes("Files") ||
      event.dataTransfer.types.includes("moc/tree-key")
    ) {
      event.preventDefault();
    }
  };
  const onDrop = (event: DragEvent, node: TreeNode) => {
    event.preventDefault();
    event.stopPropagation();
    if (root !== "workspace" || !workspaceRoot) return;
    const key = event.dataTransfer.getData("moc/tree-key");
    if (key) {
      if (node.kind === "dir") void commitMove(key, joinChildPath(node.key, fileName(key)));
      return;
    }
    if (event.dataTransfer.files.length) uploadDropped(dirFor(node), event.dataTransfer.files);
  };

  const commitMove = async (from: string, to: string) => {
    try {
      await renameFile(from, to);
      void loadDir(sessionId, fileRoot, parentPath(from));
      void loadDir(sessionId, fileRoot, parentPath(to));
    } catch (error) {
      toast.error(t("ft.move_failed", { error: errorText(error) }));
    }
  };

  const uploadDropped = (dir: string, list: FileList) =>
    void uploadFiles(sessionId, fileRoot, dir, [...list]);

  const quote = (node: TreeNode) => {
    const target = targetOf(node);
    const ref =
      target.kind === "fs"
        ? `@${workspaceCwd && target.path.startsWith(workspaceCwd) ? target.path.slice(workspaceCwd.length + 1) : target.path}`
        : target.uri;
    appendComposerReference(sessionId, ref);
  };

  const copy = (text: string) => void navigator.clipboard.writeText(text);

  const menuFor = (node: TreeNode) => {
    const session = root === "session";
    if (session) {
      return (
        <ContextMenuContent>
          {node.kind === "file" && (
            <>
              <ContextMenuItem
                onSelect={() => {
                  openFile(sessionId, targetOf(node), { pin: true });
                  onSelectFile?.();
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
            onSelectFile?.();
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
  };

  const renderRows = (nodes: TreeNode[] | undefined, depth: number) =>
    (nodes ?? []).map((node) => {
      const open = Boolean(files?.expanded[node.key]);
      const renaming = files?.naming?.kind === "rename" && files.naming.fromKey === node.key;
      const namingHere =
        files?.naming && files.naming.kind !== "rename" && files.naming.parentKey === node.key;
      return (
        <div key={node.key}>
          <ContextMenu>
            <ContextMenuTrigger asChild>
              {/* biome-ignore lint/a11y/noStaticElementInteractions lint/a11y/useKeyWithClickEvents: 行键盘导航在树容器集中处理 */}
              <div
                onClick={() => {
                  setSelected(node.key);
                  if (node.kind === "dir") toggleDir(sessionId, fileRoot, node);
                  else {
                    openFile(sessionId, targetOf(node));
                    onSelectFile?.();
                  }
                }}
                onDoubleClick={() => {
                  if (node.kind === "file") {
                    openFile(sessionId, targetOf(node), { pin: true });
                    onSelectFile?.();
                  }
                }}
                draggable={root === "workspace" && !renaming}
                onDragStart={(event) => event.dataTransfer.setData("moc/tree-key", node.key)}
                onDragOver={(event) => onDragOver(event, node)}
                onDrop={(event) => onDrop(event, node)}
              >
                <Row
                  node={node}
                  selected={selected === node.key}
                  depth={depth}
                  changed={changed.has(node.key)}
                  sessionRoot={root === "session"}
                  open={open}
                  ref={selected === node.key ? selectedRow : undefined}
                >
                  {renaming ? (
                    <NamingInput initial={node.name} sessionId={sessionId} fileRoot={fileRoot} />
                  ) : null}
                </Row>
              </div>
            </ContextMenuTrigger>
            {menuFor(node)}
          </ContextMenu>
          {namingHere && (
            <div
              className="flex h-7 items-center pr-2"
              style={{ paddingLeft: 8 + (depth + 1) * 12 }}
            >
              <span className="w-3.5 shrink-0" />
              <NamingInput initial="" sessionId={sessionId} fileRoot={fileRoot} />
            </div>
          )}
          {open && node.kind === "dir" && (
            <div>
              {files?.nodes[node.key]?.error && (
                <p className="px-8 text-xs text-destructive">{files?.nodes[node.key]?.error}</p>
              )}
              {renderRows(kidsOf(node), depth + 1)}
            </div>
          )}
        </div>
      );
    });

  return (
    <div
      role="tree"
      tabIndex={0}
      onKeyDown={onKeyDown}
      onDragOver={(event) => {
        if (event.dataTransfer.types.includes("Files")) event.preventDefault();
      }}
      onDrop={(event) => {
        if (root === "workspace" && workspaceRoot && event.dataTransfer.types.includes("Files")) {
          event.preventDefault();
          event.stopPropagation();
          if (!event.dataTransfer.types.includes("moc/tree-key"))
            uploadDropped(workspaceCwd, event.dataTransfer.files);
        }
      }}
      className="min-h-full py-1 outline-none"
    >
      {files?.loading[rootKey] && !tree ? (
        <p className="px-4 py-6 text-xs text-text-tertiary">{t("ft.reading")}</p>
      ) : tree?.error ? (
        <p className="px-4 py-6 text-xs text-destructive">{tree.error}</p>
      ) : (
        <>
          {/* 根目录级新建/重命名：根本身不在 children 列表里，命名输入补在树顶 */}
          {files?.naming &&
            files.naming.kind !== "rename" &&
            files.naming.parentKey === rootKey && (
              <div className="flex h-7 items-center pr-2" style={{ paddingLeft: 8 }}>
                <span className="w-3.5 shrink-0" />
                <NamingInput initial="" sessionId={sessionId} fileRoot={fileRoot} />
              </div>
            )}
          {renderRows(primaryNodes, 0)}
          {internalNodes.length > 0 && (
            <div className="mt-2 border-t border-border-subtle pt-1.5">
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
              {showInternal && renderRows(internalNodes, 0)}
            </div>
          )}
        </>
      )}
      <DeleteDialog sessionId={sessionId} fileRoot={fileRoot} />
      <UploadDialog sessionId={sessionId} fileRoot={fileRoot} />
    </div>
  );
}

function targetOf(node: TreeNode) {
  return node.key.includes("://")
    ? { kind: "resource" as const, uri: node.key }
    : { kind: "fs" as const, path: node.key };
}

import { rawFileUrl } from "@/lib/web-api";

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
