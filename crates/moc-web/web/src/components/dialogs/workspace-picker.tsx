// 工作区目录选择器：浏览 core 所在机器的目录并据此添加工作区。
//
// 交互对齐 deepseek-harness 的目录选择器：当前目录 + 重命名式路径跳转、逐级进入、
// 新建文件夹、显示隐藏目录；只列目录，不列文件。
//
// 文件模式（`onPickFiles`）供输入框引用 core 所在机器上的文件：同时列出文件、可跨目录多选，
// 前后端不在同一台机器时，浏览器的系统文件框只能选到前端本地文件，这里补上服务端一侧。

import {
  ArrowUpIcon,
  CheckIcon,
  ChevronRightIcon,
  FileIcon,
  FolderIcon,
  FolderOpenIcon,
  FolderPlusIcon,
  Loader2Icon,
  PencilIcon,
  PlusIcon,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { t, useT } from "@/lib/i18n";
import { cn, formatBytes } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import { RpcError } from "@/protocol/errors";
import type { FsCreateDirResult, FsDirEntry, FsListDirResult } from "@/protocol/types";
import { useUi } from "@/store/ui";

/** 目录路径的展示名：主目录显示为「主目录」，其余取最后一段。 */
function dirLabel(path: string, home?: string): string {
  if (home && path === home) return t("wsp.home");
  return path.split(/[\\/]/).filter(Boolean).at(-1) ?? path;
}

function errorMessage(error: unknown): string {
  return error instanceof RpcError ? error.message : String(error);
}

export function WorkspacePicker() {
  const t = useT();
  const picker = useUi((state) => state.folderPicker);
  const set = useUi((state) => state.set);

  const [listing, setListing] = useState<FsListDirResult | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [showHidden, setShowHidden] = useState(false);
  /** 非 `null` 时路径行是一段可编辑输入框。 */
  const [pathDraft, setPathDraft] = useState<string | null>(null);
  /** 非 `null` 时列表顶部是一行「新建文件夹」输入框。 */
  const [newName, setNewName] = useState<string | null>(null);
  const newNameRef = useRef<HTMLInputElement>(null);
  const fileMode = picker.onPickFiles !== undefined;
  /** 文件模式下已勾选的文件；跨目录保留，按勾选顺序添加。 */
  const [selected, setSelected] = useState<ReadonlyMap<string, FsDirEntry>>(new Map());

  const load = useCallback(
    async (path: string, hidden: boolean) => {
      setLoading(true);
      setError(null);
      try {
        const result = await rpc.call<FsListDirResult>("fs/list_dir", {
          path,
          show_hidden: hidden,
          include_files: fileMode,
        });
        setListing(result);
        setPathDraft(null);
        setNewName(null);
      } catch (err) {
        setError(errorMessage(err));
      } finally {
        setLoading(false);
      }
    },
    [fileMode],
  );

  // 只在打开时取起点（默认主目录），其余依赖变化由各交互自己触发重载。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 只有打开瞬间需要初始化
  useEffect(() => {
    if (!picker.open) return;
    setShowHidden(false);
    setPathDraft(null);
    setNewName(null);
    setSelected(new Map());
    void load(picker.start ?? "~", false);
  }, [picker.open]);

  useEffect(() => {
    if (newName !== null) newNameRef.current?.focus();
  }, [newName]);

  const close = () => set({ folderPicker: { open: false } });

  const confirm = () => {
    if (fileMode) picker.onPickFiles?.([...selected.values()]);
    else if (listing) picker.onPick?.(listing.path);
    else return;
    close();
  };

  const toggleFile = (entry: FsDirEntry) =>
    setSelected((current) => {
      const next = new Map(current);
      if (!next.delete(entry.path)) next.set(entry.path, entry);
      return next;
    });

  const toggleHidden = () => {
    const next = !showHidden;
    setShowHidden(next);
    if (listing) void load(listing.path, next);
  };

  const submitPath = () => {
    const raw = pathDraft?.trim();
    if (raw) void load(raw, showHidden);
  };

  const createFolder = async () => {
    const name = newName?.trim();
    if (!listing || !name) return;
    setError(null);
    try {
      const created = await rpc.call<FsCreateDirResult>("fs/create_dir", {
        parent: listing.path,
        name,
      });
      await load(created.path, showHidden);
    } catch (err) {
      setError(errorMessage(err));
    }
  };

  const label = listing ? dirLabel(listing.path, listing.home ?? undefined) : t("wsp.dir");

  return (
    <Dialog open={picker.open} onOpenChange={(open) => !open && close()}>
      <DialogContent className="max-h-[90dvh] gap-3 overflow-y-auto max-sm:p-4 sm:max-w-xl">
        <DialogHeader className="pr-8">
          <DialogTitle>{fileMode ? t("wsp.files_title") : t("wsp.title")}</DialogTitle>
        </DialogHeader>

        {/* 当前目录：常驻显示，点铅笔改成手输路径 */}
        <div className="flex h-9 min-w-0 items-center gap-1.5 rounded-md px-1">
          {pathDraft === null ? (
            <>
              <FolderOpenIcon className="size-4 shrink-0 text-muted-foreground" />
              <span className="shrink-0 text-ui font-medium text-foreground">{label}</span>
              <span
                className="min-w-0 truncate text-2xs text-muted-foreground"
                title={listing?.path}
              >
                {listing?.path}
              </span>
            </>
          ) : (
            <Input
              autoFocus
              value={pathDraft}
              onChange={(event) => setPathDraft(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  submitPath();
                }
                if (event.key === "Escape") setPathDraft(null);
              }}
              placeholder={t("wsp.path_ph")}
              className="h-7 min-w-0 flex-1 font-mono text-xs"
            />
          )}

          <div className="ml-auto flex shrink-0 items-center gap-0.5">
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              className="max-md:size-8 pointer-coarse:size-8"
              aria-label={t("wsp.up")}
              title={t("wsp.up")}
              disabled={!listing?.parent}
              onClick={() => listing?.parent && void load(listing.parent, showHidden)}
            >
              <ArrowUpIcon />
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              className="max-md:size-8 pointer-coarse:size-8"
              aria-label={pathDraft === null ? t("wsp.manual") : t("wsp.manual_off")}
              title={pathDraft === null ? t("wsp.manual") : t("wsp.manual_off")}
              onClick={() =>
                setPathDraft((draft) => (draft === null ? (listing?.path ?? "") : null))
              }
            >
              <PencilIcon />
            </Button>
          </div>
        </div>

        {/* 子目录列表 */}
        <div className="h-[min(18rem,44dvh)] overflow-y-auto rounded-lg bg-background p-1 ring-1 ring-inset ring-border-subtle">
          {newName !== null && (
            <div className="flex items-center gap-2.5 rounded-md bg-accent px-2.5 py-1.5">
              <FolderPlusIcon className="size-4 shrink-0 text-muted-foreground" />
              <Input
                ref={newNameRef}
                value={newName}
                onChange={(event) => setNewName(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") {
                    event.preventDefault();
                    void createFolder();
                  }
                  if (event.key === "Escape") setNewName(null);
                }}
                placeholder={t("wsp.new_ph")}
                className="h-7 text-ui"
              />
            </div>
          )}

          {loading ? (
            <div className="flex h-full items-center justify-center text-muted-foreground">
              <Loader2Icon className="size-4 animate-spin" />
            </div>
          ) : listing && listing.entries.length === 0 && newName === null ? (
            <p className="py-10 text-center text-xs text-muted-foreground">
              {fileMode ? t("wsp.files_empty") : t("wsp.empty")}
            </p>
          ) : (
            listing?.entries.map((entry) =>
              entry.kind === "file" ? (
                <button
                  key={entry.path}
                  type="button"
                  aria-pressed={selected.has(entry.path)}
                  onClick={() => toggleFile(entry)}
                  title={entry.path}
                  className={cn(
                    "flex h-9 w-full items-center gap-2.5 rounded-md px-2.5 text-left text-ui text-foreground transition-colors hover:bg-accent",
                    selected.has(entry.path) && "bg-accent",
                  )}
                >
                  <FileIcon className="size-4 shrink-0 text-muted-foreground" />
                  <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                  {entry.size != null && (
                    <span className="shrink-0 text-2xs text-muted-foreground tabular-nums">
                      {formatBytes(entry.size)}
                    </span>
                  )}
                  <CheckIcon
                    className={cn(
                      "size-3.5 shrink-0 text-muted-foreground",
                      !selected.has(entry.path) && "invisible",
                    )}
                  />
                </button>
              ) : (
                <button
                  key={entry.path}
                  type="button"
                  onClick={() => void load(entry.path, showHidden)}
                  className="group flex h-9 w-full items-center gap-2.5 rounded-md px-2.5 text-left text-ui text-foreground transition-colors hover:bg-accent"
                >
                  <FolderIcon className="size-4 shrink-0 text-muted-foreground" />
                  <span className="truncate">{entry.name}</span>
                  <ChevronRightIcon className="ml-auto size-3.5 shrink-0 text-muted-foreground/40 group-hover:text-muted-foreground" />
                </button>
              ),
            )
          )}
        </div>

        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}

        <DialogFooter className="flex-col items-stretch gap-2 sm:flex-row sm:items-center sm:justify-between">
          <div className="flex flex-wrap items-center gap-1">
            {!fileMode && (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="text-xs"
                disabled={!listing || newName !== null}
                onClick={() => setNewName("")}
              >
                <PlusIcon className="size-3.5" />
                {t("wsp.new")}
              </Button>
            )}
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-pressed={showHidden}
              className={cn("text-xs", showHidden ? "text-foreground" : "text-muted-foreground")}
              onClick={toggleHidden}
            >
              {t("wsp.hidden")}
            </Button>
          </div>
          <div className="flex items-center justify-end gap-2">
            <Button type="button" variant="ghost" size="sm" className="text-xs" onClick={close}>
              {t("common.cancel")}
            </Button>
            <Button
              type="button"
              size="sm"
              className="text-xs"
              disabled={fileMode ? selected.size === 0 : !listing || loading}
              onClick={confirm}
            >
              {fileMode ? t("wsp.add_files", { n: selected.size }) : t("wsp.open")}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
