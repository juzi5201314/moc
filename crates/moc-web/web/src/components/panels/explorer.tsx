// 检查面板 Explorer：顶栏左侧紧凑切换钮（Files / Changes）+ 可收起的抽屉。
// 宽面板（≥580px）与内容组并排，窄面板（<580px）在标签条下方整洁全宽切换，不遮挡顶栏。

import {
  FileCodeIcon,
  FolderIcon,
  GitCompareArrowsIcon,
  LayoutListIcon,
  XIcon,
} from "lucide-react";
import { useMemo, useRef, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { FileTree } from "@/components/files/file-tree";
import { FilesToolbar } from "@/components/files/files-toolbar";
import { DiffStat, diffStats, relativeToCwd } from "@/components/panels/diff-file";
import { aggregateSessionDiffs } from "@/components/panels/diff-panel";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { FileTypeIcon } from "@/lib/file-icon";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { type FileRoot, openFile, useFiles } from "@/store/files";
import { useLayout } from "@/store/layout";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";

/** 嵌入主顶栏最左侧的紧凑 Explorer 切换按钮（替代独立竖向导航轨，省出横向宽度）。 */
export function ExplorerToggles({ sessionId }: { sessionId: string }) {
  const t = useT();
  const explorer = usePanel((state) => selectSessionPanel(state, sessionId).explorer);
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const changedCount = useMemo(
    () =>
      new Set((diffs ?? []).flatMap((record) => record.diff.files.map((file) => file.path))).size,
    [diffs],
  );

  return (
    <div className="flex shrink-0 items-center gap-0.5">
      <IconButton
        label={t("insp.files")}
        size="xs"
        active={explorer === "files"}
        onClick={() => usePanel.getState().toggleExplorer(sessionId, "files")}
      >
        <FolderIcon />
      </IconButton>
      <Tooltip>
        <TooltipTrigger asChild>
          <button
            type="button"
            aria-label={t("insp.changes")}
            onClick={() => usePanel.getState().toggleExplorer(sessionId, "changes")}
            className={cn(
              "inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 transition-colors [&_svg]:size-3.5",
              explorer === "changes"
                ? "bg-accent text-foreground"
                : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
            )}
          >
            <GitCompareArrowsIcon />
            {changedCount > 0 && (
              <span className="min-w-4 rounded-full bg-foreground/10 px-1 text-center text-2xs leading-4 tabular-nums text-muted-foreground">
                {changedCount > 99 ? "99" : changedCount}
              </span>
            )}
          </button>
        </TooltipTrigger>
        <TooltipContent side="bottom">{t("insp.changes")}</TooltipContent>
      </Tooltip>
    </div>
  );
}

/** Explorer 抽屉内容：Files 文件树或 Changes 修改列表。 */
export function ExplorerDrawer({
  sessionId,
  onSelect,
  onClose,
}: {
  sessionId: string;
  /** 窄面板模式下选中文件/变更后收起抽屉回到内容区。 */
  onSelect?: () => void;
  /** 窄面板模式下在抽屉头部提供收起按钮。 */
  onClose?: () => void;
}) {
  const explorer = usePanel((state) => selectSessionPanel(state, sessionId).explorer);
  if (explorer === "files") {
    return <FilesExplorer sessionId={sessionId} onSelectFile={onSelect} onClose={onClose} />;
  }
  if (explorer === "changes") {
    return <ChangesExplorer sessionId={sessionId} onSelect={onSelect} onClose={onClose} />;
  }
  return null;
}

function FilesExplorer({
  sessionId,
  onSelectFile,
  onClose,
}: {
  sessionId: string;
  onSelectFile?: () => void;
  onClose?: () => void;
}) {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const root = useFiles((state) => state.bySession[sessionId]?.root ?? "workspace");
  const draft = useSessions((state) => state.draftSession);
  const cwd = useTranscript((state) =>
    isDraft ? draft?.cwd : state.bySession[sessionId]?.info.cwd,
  );
  const workspaceRoot: FileRoot | null = cwd ? { kind: "workspace", cwd } : null;

  return (
    <div className="flex h-full min-h-0 flex-col bg-background">
      <FilesToolbar sessionId={sessionId} workspaceRoot={workspaceRoot} onClose={onClose} />
      {isDraft && root === "session" ? (
        <PanelEmpty title={t("ft.draft_hint")} />
      ) : !cwd && root === "workspace" ? (
        <PanelEmpty title={t("ft.no_cwd")} />
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto">
          <FileTree
            sessionId={sessionId}
            workspaceRoot={workspaceRoot}
            onSelectFile={onSelectFile}
          />
        </div>
      )}
    </div>
  );
}

function ChangesExplorer({
  sessionId,
  onSelect,
  onClose,
}: {
  sessionId: string;
  onSelect?: () => void;
  onClose?: () => void;
}) {
  const t = useT();
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd);
  const activeKey = usePanel((state) => {
    const panel = selectSessionPanel(state, sessionId);
    return panel.groups[panel.focusedGroup].active;
  });
  const files = useMemo(() => aggregateSessionDiffs(diffs), [diffs]);
  const totals = useMemo(() => {
    let added = 0;
    let removed = 0;
    for (const file of files) {
      const s = diffStats(file);
      added += s.added;
      removed += s.removed;
    }
    return { added, removed };
  }, [files]);

  return (
    <div className="flex h-full min-h-0 flex-col bg-background">
      <div className="flex h-9 shrink-0 items-center gap-1.5 border-b border-border-subtle px-2.5">
        <span className="truncate text-ui font-medium text-foreground">{t("insp.changes")}</span>
        {files.length > 0 && <DiffStat {...totals} />}
        <div className="ml-auto flex items-center gap-0.5">
          <IconButton
            label={t("panel.changes_overview")}
            size="xs"
            onClick={() => {
              usePanel.getState().openTab(sessionId, { kind: "changes" }, { preview: false });
              onSelect?.();
            }}
          >
            <LayoutListIcon />
          </IconButton>
          {onClose && (
            <IconButton label={t("insp.close")} size="xs" onClick={onClose}>
              <XIcon />
            </IconButton>
          )}
        </div>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto py-1">
        {files.length === 0 ? (
          <PanelEmpty title={t("insp.no_changes")} hint={t("insp.no_changes_hint")} />
        ) : (
          files.map((file) => {
            const rel = relativeToCwd(file.path, cwd);
            const slash = Math.max(rel.lastIndexOf("/"), rel.lastIndexOf("\\"));
            const dir = slash >= 0 ? rel.slice(0, slash) : "";
            const name = slash >= 0 ? rel.slice(slash + 1) : rel;
            const stats = diffStats(file);
            const isSelected = activeKey === `diff:${file.path}`;
            const isUri = /^[\w+.-]+:\/\//.test(file.path);

            return (
              <div
                key={file.path}
                className={cn(
                  "group/chg mx-1.5 flex h-7 items-center gap-1.5 rounded-md px-1.5 text-ui transition-colors",
                  isSelected
                    ? "bg-accent text-foreground"
                    : "text-foreground/85 hover:bg-surface-hover hover:text-foreground",
                )}
              >
                <button
                  type="button"
                  title={rel}
                  onClick={() => {
                    usePanel
                      .getState()
                      .openTab(sessionId, { kind: "diff", path: file.path }, { preview: true });
                    onSelect?.();
                  }}
                  onDoubleClick={() => {
                    usePanel
                      .getState()
                      .openTab(sessionId, { kind: "diff", path: file.path }, { preview: false });
                    onSelect?.();
                  }}
                  className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                >
                  <FileTypeIcon name={name} className="size-3.5 shrink-0" />
                  <span className="shrink-0 truncate">{name}</span>
                  {dir && (
                    <span className="min-w-0 flex-1 truncate text-2xs text-text-tertiary">
                      {dir}
                    </span>
                  )}
                </button>
                <DiffStat {...stats} className="group-hover/chg:hidden" />
                <button
                  type="button"
                  aria-label={t("panel.open_file")}
                  title={t("panel.open_file")}
                  onClick={() => {
                    openFile(
                      sessionId,
                      isUri
                        ? { kind: "resource", uri: file.path }
                        : { kind: "fs", path: file.path },
                      { pin: true },
                    );
                    onSelect?.();
                  }}
                  className="hidden size-5 shrink-0 items-center justify-center rounded text-text-tertiary hover:text-foreground group-hover/chg:flex"
                >
                  <FileCodeIcon className="size-3.5" />
                </button>
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}

/** 宽屏并排模式下的 Explorer 拖拽调宽手柄。 */
export function ExplorerResizer() {
  const [dragging, setDragging] = useState(false);
  const drag = useRef<number | null>(null);
  return (
    // biome-ignore lint/a11y/useSemanticElements: 需要 block 热区尺寸，<hr> 不能包裹子指示线
    <div
      role="separator"
      aria-orientation="vertical"
      className="group relative -ml-1 w-2 shrink-0 cursor-col-resize"
      onPointerDown={(event) => {
        event.preventDefault();
        drag.current = event.clientX;
        setDragging(true);
        event.currentTarget.setPointerCapture(event.pointerId);
      }}
      onPointerMove={(event) => {
        if (drag.current === null) return;
        const delta = event.clientX - drag.current;
        drag.current = event.clientX;
        useLayout.getState().setFilesTreeWidth(useLayout.getState().filesTreeWidth + delta);
      }}
      onPointerUp={() => {
        drag.current = null;
        setDragging(false);
      }}
      onPointerCancel={() => {
        drag.current = null;
        setDragging(false);
      }}
    >
      <div
        className={cn(
          "absolute inset-y-0 left-1/2 w-px -translate-x-1/2 transition-colors",
          dragging ? "bg-foreground/20" : "bg-transparent group-hover:bg-border-strong",
        )}
      />
    </div>
  );
}
