// 检查面板 Explorer：顶栏左侧单一开关按钮 + 抽屉内 Files / Changes 切换。
// 宽面板（≥660px）与内容区并排显示；窄面板（<660px）在顶栏下方全宽切换。

import { FileCodeIcon, FolderIcon, LayoutListIcon } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { useFrozenValue } from "@/components/common/motion";
import { FileTree } from "@/components/files/file-tree";
import { FilesExplorerActions, FilesRootPicker } from "@/components/files/files-toolbar";
import {
  aggregateSessionDiffs,
  DiffStat,
  diffStats,
  relativeToCwd,
} from "@/components/panels/diff-file";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { FileTypeIcon } from "@/lib/file-icon";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { type FileRoot, openFile, useFiles } from "@/store/files";
import { useLayout } from "@/store/layout";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";

/** 主顶栏最左侧 Explorer 开关按钮：记住上次视图，有变更且收起时在右上角显示品牌提示点。 */
export function ExplorerToggle({ sessionId }: { sessionId: string }) {
  const t = useT();
  const explorer = usePanel((state) => selectSessionPanel(state, sessionId).explorer);
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const lastViewRef = useRef<"files" | "changes">("files");

  useEffect(() => {
    if (explorer === "files" || explorer === "changes") {
      lastViewRef.current = explorer;
    }
  }, [explorer]);

  const hasChanges = useMemo(
    () => (diffs ?? []).some((record) => record.diff.files.length > 0),
    [diffs],
  );

  return (
    <div className="relative shrink-0">
      <IconButton
        label={t("panel.explorer")}
        size="sm"
        active={explorer !== null}
        onClick={() => {
          const panel = usePanel.getState();
          if (explorer !== null) panel.setExplorer(sessionId, null);
          else panel.setExplorer(sessionId, lastViewRef.current);
        }}
      >
        <FolderIcon />
      </IconButton>
      {hasChanges && explorer === null && (
        <span className="pointer-events-none absolute top-1 right-1 size-1.5 rounded-full bg-brand" />
      )}
    </div>
  );
}

/** Explorer 抽屉内容：顶部统一 Files / Changes 无框切换 + 按需极简操作区。 */
export function ExplorerDrawer({
  sessionId,
  onSelect,
}: {
  sessionId: string;
  /** 窄面板模式下选中文件/变更后收起抽屉回到内容区。 */
  onSelect?: () => void;
}) {
  const t = useT();
  const explorer = usePanel((state) => selectSessionPanel(state, sessionId).explorer);
  const displayExplorer = useFrozenValue(explorer);
  const isDraft = sessionId === "draft-session";
  const draft = useSessions((state) => state.draftSession);
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const cwd = useTranscript((state) =>
    isDraft ? draft?.cwd : state.bySession[sessionId]?.info.cwd,
  );
  const workspaceRoot: FileRoot | null = cwd ? { kind: "workspace", cwd } : null;

  const changedCount = useMemo(
    () =>
      new Set((diffs ?? []).flatMap((record) => record.diff.files.map((file) => file.path))).size,
    [diffs],
  );

  if (!displayExplorer) return null;

  return (
    <div className="flex h-full min-h-0 flex-col bg-background">
      {/* 统一抽屉顶栏：左侧无框 Files / Changes 切换，右侧仅放 1–2 个精炼动作钮。 */}
      <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-3">
        <div className="flex min-w-0 items-center gap-0.5">
          <button
            type="button"
            onClick={() => usePanel.getState().setExplorer(sessionId, "files")}
            className={cn(
              "inline-flex h-7 items-center rounded-md px-2 text-ui transition-colors",
              displayExplorer === "files"
                ? "bg-accent font-medium text-foreground"
                : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
            )}
          >
            {t("insp.files")}
          </button>
          <button
            type="button"
            onClick={() => usePanel.getState().setExplorer(sessionId, "changes")}
            className={cn(
              "inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-ui transition-colors",
              displayExplorer === "changes"
                ? "bg-accent font-medium text-foreground"
                : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
            )}
          >
            <span>{t("insp.changes")}</span>
            {changedCount > 0 && (
              <span className="text-2xs tabular-nums text-text-tertiary">
                {changedCount > 99 ? "99+" : changedCount}
              </span>
            )}
          </button>
        </div>

        {displayExplorer === "files" ? (
          <FilesExplorerActions sessionId={sessionId} workspaceRoot={workspaceRoot} />
        ) : (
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
        )}
      </div>

      <div key={displayExplorer} className="moc-fade-in flex min-h-0 flex-1 flex-col">
        {displayExplorer === "files" ? (
          <FilesExplorerBody
            sessionId={sessionId}
            isDraft={isDraft}
            cwd={cwd}
            workspaceRoot={workspaceRoot}
            onSelectFile={onSelect}
          />
        ) : (
          <ChangesExplorerBody sessionId={sessionId} onSelect={onSelect} />
        )}
      </div>
    </div>
  );
}

function FilesExplorerBody({
  sessionId,
  isDraft,
  cwd,
  workspaceRoot,
  onSelectFile,
}: {
  sessionId: string;
  isDraft: boolean;
  cwd: string | undefined;
  workspaceRoot: FileRoot | null;
  onSelectFile?: () => void;
}) {
  const t = useT();
  const root = useFiles((state) => state.bySession[sessionId]?.root ?? "workspace");
  const scrollRef = useRef<HTMLDivElement>(null);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <FilesRootPicker sessionId={sessionId} workspaceRoot={workspaceRoot} />
      {isDraft && root === "session" ? (
        <PanelEmpty title={t("ft.draft_hint")} />
      ) : !cwd && root === "workspace" ? (
        <PanelEmpty title={t("ft.no_cwd")} />
      ) : (
        <div ref={scrollRef} className="min-h-0 flex-1 overflow-y-auto pb-3">
          <FileTree
            sessionId={sessionId}
            workspaceRoot={workspaceRoot}
            onSelectFile={onSelectFile}
            scrollRef={scrollRef}
          />
        </div>
      )}
    </div>
  );
}

function ChangesExplorerBody({
  sessionId,
  onSelect,
}: {
  sessionId: string;
  onSelect?: () => void;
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

  if (files.length === 0) {
    return <PanelEmpty title={t("insp.no_changes")} hint={t("insp.no_changes_hint")} />;
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-8 shrink-0 items-center justify-between px-4 text-xs text-text-tertiary">
        <span>{t("cp.files_n", { n: files.length })}</span>
        <DiffStat {...totals} />
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto pb-3">
        {files.map((file) => {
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
                "group/chg mx-2 flex h-8 items-center gap-2 rounded-lg px-2 text-ui transition-colors",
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
                className="flex min-w-0 flex-1 items-center gap-2 text-left"
              >
                <FileTypeIcon name={name} className="size-3.5 shrink-0" />
                <span className="shrink-0 truncate">{name}</span>
                {dir && (
                  <span className="min-w-0 flex-1 truncate text-2xs text-text-tertiary">{dir}</span>
                )}
              </button>
              <div className="relative flex shrink-0 items-center justify-end">
                <DiffStat
                  {...stats}
                  className="transition-opacity duration-140 group-hover/chg:opacity-0"
                />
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
                  className="pointer-events-none absolute right-0 flex size-6 items-center justify-center rounded-md text-text-tertiary opacity-0 transition-opacity duration-140 hover:text-foreground group-hover/chg:pointer-events-auto group-hover/chg:opacity-100"
                >
                  <FileCodeIcon className="size-3.5" />
                </button>
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}

/** 宽屏并排模式下的 Explorer 拖拽调宽手柄。 */
export function ExplorerResizer({
  onResizingChange,
}: {
  onResizingChange?: (dragging: boolean) => void;
} = {}) {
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
        onResizingChange?.(true);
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
        onResizingChange?.(false);
      }}
      onPointerCancel={() => {
        drag.current = null;
        setDragging(false);
        onResizingChange?.(false);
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
