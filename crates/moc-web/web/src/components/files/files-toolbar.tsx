// 文件浏览器的根选择器与极简操作组：将低频文件树操作收纳进下拉菜单，
// 避免窄树顶栏堆满小图标导致工作区目录名被截断。

import { ChevronDownIcon, MoreHorizontalIcon, SearchIcon } from "lucide-react";
import { useRef } from "react";
import { IconButton } from "@/components/common/icon-button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { type MsgKey, useT } from "@/lib/i18n";
import {
  type FileRoot,
  refreshExpanded,
  setFileRoot,
  startNaming,
  uploadFiles,
  useFiles,
} from "@/store/files";
import { useLayout } from "@/store/layout";
import { useUi } from "@/store/ui";

/** 根目录切换器：独占一行左侧充裕空间，完整展示工作区目录名或 Session 空间。 */
export function FilesRootPicker({
  sessionId,
  workspaceRoot,
}: {
  sessionId: string;
  workspaceRoot: FileRoot | null;
}) {
  const t = useT();
  const root = useFiles((state) => state.bySession[sessionId]?.root ?? "workspace");
  const cwd = workspaceRoot?.kind === "workspace" ? workspaceRoot.cwd : null;
  const rootLabel =
    root === "workspace"
      ? (cwd?.split("/").filter(Boolean).at(-1) ?? t("ft.workspace"))
      : t("ft.session");

  return (
    <div className="flex h-9 shrink-0 items-center px-2">
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            className="flex h-7 max-w-full min-w-0 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground data-[state=open]:bg-accent data-[state=open]:text-foreground"
          >
            <span className="truncate">{rootLabel}</span>
            <ChevronDownIcon className="size-3.5 shrink-0 text-text-tertiary" />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="w-44">
          {(
            [
              ["workspace", "ft.workspace" as MsgKey],
              ["session", "ft.session" as MsgKey],
            ] as const
          ).map(([id, label]) => (
            <DropdownMenuCheckboxItem
              key={id}
              checked={root === id}
              onCheckedChange={() => setFileRoot(sessionId, id)}
            >
              {t(label)}
            </DropdownMenuCheckboxItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

/** 文件树操作组：仅保留 Quick open 与更多菜单（新建、上传、刷新、折叠、隐藏文件均收于其中）。 */
export function FilesExplorerActions({
  sessionId,
  workspaceRoot,
}: {
  sessionId: string;
  workspaceRoot: FileRoot | null;
}) {
  const t = useT();
  const root = useFiles((state) => state.bySession[sessionId]?.root ?? "workspace");
  const hidden = useLayout((state) => state.filesShowHidden);
  const inputRef = useRef<HTMLInputElement>(null);
  const cwd = workspaceRoot?.kind === "workspace" ? workspaceRoot.cwd : null;
  const sessionRoot: FileRoot = { kind: "session", sessionId };

  const refresh = () => {
    const target = root === "workspace" ? workspaceRoot : sessionRoot;
    if (target) refreshExpanded(sessionId, target);
  };

  const startCreate = (kind: "new-file" | "new-dir") => {
    if (!workspaceRoot || !cwd) return;
    startNaming(sessionId, { parentKey: cwd, name: "", kind });
  };

  const upload = (files: FileList | null) => {
    if (!files || !workspaceRoot || !cwd) return;
    void uploadFiles(sessionId, workspaceRoot, cwd, [...files]);
  };

  const collapseAll = () =>
    useFiles.setState((state) => {
      const current = state.bySession[sessionId];
      return current
        ? { bySession: { ...state.bySession, [sessionId]: { ...current, expanded: {} } } }
        : state;
    });

  return (
    <div className="flex shrink-0 items-center gap-0.5">
      <IconButton
        label={t("nt.quick_open")}
        shortcut="Ctrl P"
        size="xs"
        onClick={() => useUi.getState().set({ quickOpen: true })}
      >
        <SearchIcon />
      </IconButton>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <span>
            <IconButton label={t("sb.more")} size="xs">
              <MoreHorizontalIcon />
            </IconButton>
          </span>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-48">
          {root === "workspace" && cwd && (
            <>
              <DropdownMenuItem onSelect={() => startCreate("new-file")}>
                {t("ft.new_file")}
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => startCreate("new-dir")}>
                {t("ft.new_dir")}
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={() => inputRef.current?.click()}>
                {t("ft.upload")}
              </DropdownMenuItem>
              <DropdownMenuSeparator />
            </>
          )}
          <DropdownMenuItem onSelect={refresh}>{t("ft.refresh")}</DropdownMenuItem>
          <DropdownMenuItem onSelect={collapseAll}>{t("ft.collapse")}</DropdownMenuItem>
          {root === "workspace" && (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuCheckboxItem
                checked={hidden}
                onCheckedChange={(checked) => useLayout.getState().setFilesShowHidden(checked)}
              >
                {t("wsp.hidden")}
              </DropdownMenuCheckboxItem>
            </>
          )}
        </DropdownMenuContent>
      </DropdownMenu>
      <input
        ref={inputRef}
        type="file"
        multiple
        hidden
        onChange={(event) => {
          upload(event.target.files);
          event.target.value = "";
        }}
      />
    </div>
  );
}
