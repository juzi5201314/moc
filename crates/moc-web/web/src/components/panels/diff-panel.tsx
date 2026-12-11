// 单文件 Diff 标签视图与会话变更总览视图。
// 聚合逻辑供 DiffTabView、ChangesTabView、Explorer Changes 列表共用。

import { ChevronRightIcon, CopyIcon, ExternalLinkIcon, FileCodeIcon } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { HistoryReadStatus } from "@/components/chat/history-content";
import { IconButton } from "@/components/common/icon-button";
import {
  DiffBody,
  DiffFile,
  DiffStat,
  diffStats,
  relativeToCwd,
} from "@/components/panels/diff-file";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { isSessionArtifactPath } from "@/lib/artifacts";
import { t, useT } from "@/lib/i18n";
import type { SessionView, TranscriptFileDiff } from "@/lib/transcript-model";
import { cn } from "@/lib/utils";
import type { ToolFileDiff } from "@/protocol/types";
import { openFile } from "@/store/files";
import { readHistoryView } from "@/store/history-view";
import { usePanel } from "@/store/panel";
import { useTranscript } from "@/store/transcript";
import { viewReadSignal } from "@/store/view-reads";

/** 将会话内同一路径的多次编辑按先后顺序合并为单文件 diff（排除会话私有资源 URI）。 */
export function aggregateSessionDiffs(
  diffs: SessionView["diffs"] | undefined,
): TranscriptFileDiff[] {
  const byPath = new Map<string, TranscriptFileDiff>();
  for (const record of diffs ?? []) {
    for (const file of record.diff.files) {
      if (isSessionArtifactPath(file.path)) continue;
      const existing = byPath.get(file.path);
      if (!existing) {
        byPath.set(file.path, { ...file, hunks: [...file.hunks] });
        continue;
      }
      if (existing.historyStat || file.historyStat) {
        const left = diffStats(existing);
        const right = diffStats(file);
        existing.historyStat = {
          path: file.path,
          added: left.added + right.added,
          removed: left.removed + right.removed,
        };
      }
      existing.hunks.push(...file.hunks);
    }
  }
  return [...byPath.values()];
}

function DeferredDiffBody({
  sessionId,
  file,
  records,
  maxHeight,
}: {
  sessionId: string;
  file: TranscriptFileDiff;
  records: SessionView["diffs"];
  maxHeight?: number;
}) {
  const signal = viewReadSignal(sessionId);
  const [attempt, setAttempt] = useState(0);
  const [loaded, setLoaded] = useState<{
    file: TranscriptFileDiff;
    signal: AbortSignal | undefined;
    hunks?: ToolFileDiff["hunks"];
    error?: unknown;
  }>();
  // biome-ignore lint/correctness/useExhaustiveDependencies: 重试相同文件
  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      const hunks: ToolFileDiff["hunks"] = [];
      for (const record of records) {
        if (cancelled || signal?.aborted) return;
        const part = record.diff.files.find(({ path }) => path === file.path);
        if (!part) continue;
        if (record.historyDetail) {
          const payload = await readHistoryView(sessionId, record.historyDetail);
          if (payload.kind === "children") throw new Error(t("hist.no_page"));
          const patch = payload.kind === "child" ? payload.call.diff : payload.entry.tool?.diff;
          const original = patch?.files.find(({ path }) => path === file.path);
          if (original) hunks.push(...original.hunks);
        } else {
          hunks.push(...part.hunks);
        }
      }
      if (!cancelled && !signal?.aborted) setLoaded({ file, signal, hunks });
    };
    void load().catch((error) => {
      if (!cancelled && !signal?.aborted) setLoaded({ file, signal, error });
    });
    return () => {
      cancelled = true;
    };
  }, [sessionId, file, records, signal, attempt]);
  const current = loaded?.file === file && loaded.signal === signal ? loaded : undefined;
  return current?.hunks ? (
    <DiffBody file={{ path: file.path, hunks: current.hunks }} maxHeight={maxHeight} />
  ) : (
    <div className="px-3">
      <HistoryReadStatus
        error={current?.error}
        retry={() => {
          setLoaded(undefined);
          setAttempt((n) => n + 1);
        }}
      />
    </div>
  );
}

function PathBreadcrumb({ path }: { path: string }) {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return (
    <span
      title={path}
      className="flex min-w-0 flex-1 items-center gap-0.5 overflow-hidden text-xs text-muted-foreground"
    >
      {parts.map((part, index) => {
        const last = index === parts.length - 1;
        return (
          <span
            // biome-ignore lint/suspicious/noArrayIndexKey: 路径段可重名，顺序即身份
            key={index}
            className={cn("flex min-w-0 items-center gap-0.5", last ? "shrink-0" : "shrink")}
          >
            {index > 0 && <ChevronRightIcon className="size-3 shrink-0 text-text-tertiary" />}
            <span className={cn("truncate", last && "text-foreground")}>{part}</span>
          </span>
        );
      })}
    </span>
  );
}

/** 独立单文件 Diff 标签：全高展示该文件在当前会话的所有变更 hunk。 */
export function DiffTabView({ sessionId, path }: { sessionId: string; path: string }) {
  const t = useT();
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd);
  const file = useMemo(
    () => aggregateSessionDiffs(diffs).find((item) => item.path === path),
    [diffs, path],
  );
  const displayPath = relativeToCwd(path, cwd);
  const isUri = /^[\w+.-]+:\/\//.test(path);

  const openSource = () => {
    openFile(sessionId, isUri ? { kind: "resource", uri: path } : { kind: "fs", path }, {
      pin: true,
    });
  };

  if (!file) {
    return <PanelEmpty title={t("insp.no_changes")} hint={displayPath} />;
  }

  const stats = diffStats(file);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-10 shrink-0 items-center gap-2 border-b border-border-subtle px-4">
        <PathBreadcrumb path={displayPath} />
        <DiffStat {...stats} />
        <IconButton
          label={t("sb.copy_path")}
          size="xs"
          onClick={() => {
            void navigator.clipboard.writeText(displayPath);
            toast.success(t("th.copied"));
          }}
        >
          <CopyIcon />
        </IconButton>
        <IconButton label={t("panel.open_file")} size="xs" onClick={openSource}>
          <FileCodeIcon />
        </IconButton>
      </div>
      <div className="min-h-0 flex-1 overflow-auto bg-code">
        {file.historyStat && diffs ? (
          <DeferredDiffBody sessionId={sessionId} file={file} records={diffs} />
        ) : (
          <DiffBody file={file} />
        )}
      </div>
    </div>
  );
}

/** 变更总览标签：按文件折叠汇总，可一键点开单文件 Diff 标签或源文件。 */
export function ChangesTabView({ sessionId }: { sessionId: string }) {
  const t = useT();
  const diffs = useTranscript((state) => state.bySession[sessionId]?.diffs);
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd);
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
    <div className="flex h-full min-h-0 flex-col overflow-y-auto">
      <div className="flex h-10 shrink-0 items-center gap-2 px-4">
        <span className="text-xs font-medium text-muted-foreground">
          {t("cp.files_n", { n: files.length })}
        </span>
        <DiffStat {...totals} />
      </div>
      <div className="flex flex-col gap-3 px-4 pb-6">
        {files.map((file) => {
          const isUri = /^[\w+.-]+:\/\//.test(file.path);
          return (
            <DiffFile
              key={file.path}
              file={file}
              cwd={cwd}
              defaultOpen={files.length <= 3 && !file.historyStat}
              renderBody={
                file.historyStat && diffs
                  ? () => (
                      <DeferredDiffBody
                        sessionId={sessionId}
                        file={file}
                        records={diffs}
                        maxHeight={480}
                      />
                    )
                  : undefined
              }
              maxHeight={480}
              actions={
                <>
                  <IconButton
                    label={t("panel.open_diff_tab")}
                    size="xs"
                    onClick={() =>
                      usePanel
                        .getState()
                        .openTab(sessionId, { kind: "diff", path: file.path }, { preview: false })
                    }
                  >
                    <ExternalLinkIcon />
                  </IconButton>
                  <IconButton
                    label={t("panel.open_file")}
                    size="xs"
                    onClick={() =>
                      openFile(
                        sessionId,
                        isUri
                          ? { kind: "resource", uri: file.path }
                          : { kind: "fs", path: file.path },
                        { pin: true },
                      )
                    }
                  >
                    <FileCodeIcon />
                  </IconButton>
                </>
              }
            />
          );
        })}
      </div>
    </div>
  );
}
