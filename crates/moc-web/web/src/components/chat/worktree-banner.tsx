// 会话顶部 Worktree 状态横幅：
// - preparing：显示准备阶段实时进度条；
// - prepare_failed：阻断提示 + 三选一（忽略继续 / 重试 / 回滚并删除）；
// - cleaned：工作树已回收（只读历史）+ 一键「重建工作树」或「切换到主仓库继续」。

import {
  AlertTriangleIcon,
  ArchiveIcon,
  FolderGit2Icon,
  Loader2Icon,
  RotateCcwIcon,
  Trash2Icon,
} from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { useWorktrees } from "@/store/worktrees";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function WorktreeBanner({ sessionId }: { sessionId: string }) {
  const t = useT();
  const worktree = useTranscript((state) => state.bySession[sessionId]?.info.worktree);
  const progress = useTranscript((state) => state.bySession[sessionId]?.worktreeProgress);
  const [busy, setBusy] = useState(false);

  if (!worktree && !progress) return null;

  const status = worktree?.status;

  if (status === "preparing" || (progress && status !== "prepare_failed" && status !== "cleaned")) {
    return (
      <div className="mx-auto flex w-full max-w-[46rem] items-center gap-2 rounded-xl bg-accent/60 px-3.5 py-2 text-xs text-muted-foreground">
        <Loader2Icon className="size-3.5 shrink-0 animate-spin text-brand" />
        <span className="font-medium text-foreground">{progress?.phase ?? t("wt.creating")}</span>
        {progress?.detail && (
          <span className="min-w-0 truncate font-mono text-2xs text-text-tertiary">
            {progress.detail}
          </span>
        )}
      </div>
    );
  }

  if (status === "prepare_failed" && worktree) {
    const runDecision = async (action: "ignore_and_continue" | "retry" | "rollback_delete") => {
      if (busy) return;
      setBusy(true);
      try {
        const res = await useWorktrees.getState().prepareAction(sessionId, action);
        if (res.deleted) {
          useTabs.getState().close(sessionId);
          useTranscript.getState().drop(sessionId);
          toast.success(t("wt.removed_toast"));
        } else if (res.session) {
          const updated = res.session;
          useTranscript.getState().mutate(sessionId, (view) => {
            view.info = updated;
            view.worktreeProgress = null;
          });
          if (updated.worktree?.status === "active") {
            toast.success(t("wt.recreated_toast"));
          }
        }
      } catch (error) {
        toast.error(t("wt.action_failed", { error: errorText(error) }));
      } finally {
        setBusy(false);
      }
    };

    return (
      <div className="mx-auto flex w-full max-w-[46rem] flex-col gap-2.5 rounded-xl bg-warn/10 px-4 py-3 text-xs">
        <div className="flex items-start gap-2.5">
          <AlertTriangleIcon className="mt-0.5 size-4 shrink-0 text-warn" />
          <div className="min-w-0 flex-1 space-y-1">
            <div className="font-medium text-foreground">{t("wt.prepare_failed_title")}</div>
            <p className="break-words text-muted-foreground">
              {t("wt.prepare_failed_desc", { error: worktree.prepare_error ?? "" })}
            </p>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2 pl-6">
          <Button
            size="xs"
            variant="default"
            disabled={busy}
            onClick={() => void runDecision("retry")}
            className="gap-1.5"
          >
            {busy ? (
              <Loader2Icon className="size-3 animate-spin" />
            ) : (
              <RotateCcwIcon className="size-3" />
            )}
            {t("common.retry")}
          </Button>
          <Button
            size="xs"
            variant="secondary"
            disabled={busy}
            onClick={() => void runDecision("ignore_and_continue")}
          >
            {t("wt.ignore_continue")}
          </Button>
          <Button
            size="xs"
            variant="destructive"
            disabled={busy}
            onClick={() => void runDecision("rollback_delete")}
            className="gap-1.5"
          >
            <Trash2Icon className="size-3" />
            {t("wt.rollback_delete")}
          </Button>
        </div>
      </div>
    );
  }

  if (status === "cleaned" && worktree) {
    const handleRecover = async (switchToMain: boolean) => {
      if (busy) return;
      setBusy(true);
      try {
        const res = await useWorktrees.getState().recreateSessionWorktree(sessionId, switchToMain);
        useTranscript.getState().mutate(sessionId, (view) => {
          view.info = res.session;
          view.worktreeProgress = null;
        });
        toast.success(switchToMain ? t("wt.switched_main_toast") : t("wt.recreated_toast"));
      } catch (error) {
        toast.error(t("wt.action_failed", { error: errorText(error) }));
      } finally {
        setBusy(false);
      }
    };

    return (
      <div className="mx-auto flex w-full max-w-[46rem] flex-wrap items-center justify-between gap-3 rounded-xl bg-accent/60 px-4 py-2.5 text-xs">
        <div className="flex min-w-0 items-start gap-2.5">
          <ArchiveIcon className="mt-0.5 size-4 shrink-0 text-text-tertiary" />
          <div className="min-w-0 space-y-0.5">
            <div className="font-medium text-foreground">{t("wt.cleaned_title")}</div>
            <p className="text-muted-foreground">{t("wt.cleaned_desc")}</p>
          </div>
        </div>
        <div className="flex shrink-0 flex-wrap items-center gap-2">
          <Button
            size="xs"
            variant="default"
            disabled={busy}
            onClick={() => void handleRecover(false)}
            className="gap-1.5"
          >
            {busy ? (
              <Loader2Icon className="size-3 animate-spin" />
            ) : (
              <RotateCcwIcon className="size-3" />
            )}
            {t("wt.recreate")}
          </Button>
          <Button
            size="xs"
            variant="secondary"
            disabled={busy}
            onClick={() => void handleRecover(true)}
            className="gap-1.5"
          >
            <FolderGit2Icon className="size-3" />
            {t("wt.switch_main")}
          </Button>
        </div>
      </div>
    );
  }

  return null;
}
