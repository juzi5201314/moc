import { AlertTriangleIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { toast } from "sonner";
import { useFrozenValue } from "@/components/common/motion";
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
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { RpcError } from "@/protocol/errors";
import type { WorktreeDeleteAction } from "@/protocol/types";
import { deleteSession } from "@/store/lifecycle";
import { allSessions, useSessions } from "@/store/sessions";
import { useUi } from "@/store/ui";

type DirtyConfirmData = {
  dirtyFiles: number;
  ahead: number;
  merged: boolean;
  branch?: string;
};

function parseWorktreeConfirmError(error: unknown): DirtyConfirmData | null {
  if (!(error instanceof RpcError) || !error.data || typeof error.data !== "object") return null;
  const data = error.data as Record<string, unknown>;
  if (data.kind !== "worktree_delete_confirm") return null;
  const st =
    data.status && typeof data.status === "object"
      ? (data.status as Record<string, unknown>)
      : null;
  const dirtyFiles = st
    ? (typeof st.staged === "number" ? st.staged : 0) +
      (typeof st.unstaged === "number" ? st.unstaged : 0) +
      (typeof st.untracked === "number" ? st.untracked : 0) +
      (typeof st.conflicted === "number" ? st.conflicted : 0)
    : 0;
  const ahead = typeof data.ahead === "number" ? data.ahead : 0;
  const merged = data.merged === true;
  const branch = typeof data.branch === "string" ? data.branch : undefined;
  return { dirtyFiles, ahead, merged, branch };
}

export function DeleteSessionDialog() {
  const t = useT();
  const target = useUi((state) => state.confirmDelete);
  const displayTarget = useFrozenValue(target);
  const sessionInfo = useSessions((state) => {
    if (!target) return undefined;
    return state.extra[target.id] ?? state.list.find((s) => s.id === target.id);
  });
  const sharedByOthers = useSessions((state) => {
    const wtId = sessionInfo?.worktree?.id;
    if (!target || !wtId) return false;
    return allSessions(state).some(
      (s) => s.id !== target.id && s.worktree?.id === wtId && s.worktree.status !== "cleaned",
    );
  });

  const hasManagedActiveWt = Boolean(
    sessionInfo?.worktree?.managed &&
      sessionInfo.worktree.status !== "cleaned" &&
      sessionInfo.worktree.status !== "detached_main",
  );

  const [busy, setBusy] = useState(false);
  const [cleanWorktree, setCleanWorktree] = useState(true);
  const [dirtyConfirm, setDirtyConfirm] = useState<DirtyConfirmData | null>(null);
  const [deleteBranchToo, setDeleteBranchToo] = useState(false);
  const [transfer, setTransfer] = useState(0);

  useEffect(() => {
    if (target) {
      setCleanWorktree(true);
      setTransfer(0);
      setDirtyConfirm(null);
      setDeleteBranchToo(false);
    }
  }, [target]);

  const close = () => {
    setDirtyConfirm(null);
    useUi.getState().set({ confirmDelete: null });
  };

  const runDelete = async (action?: WorktreeDeleteAction) => {
    if (!target || busy) return;
    setBusy(true);
    try {
      const resolvedAction: WorktreeDeleteAction | undefined =
        action ?? (hasManagedActiveWt ? (cleanWorktree ? "default" : "keep") : undefined);
      await deleteSession(target.id, resolvedAction);
      close();
      toast.success(t("session.deleted"));
    } catch (error) {
      if (
        error instanceof RpcError &&
        error.data &&
        typeof error.data === "object" &&
        "kind" in error.data &&
        error.data.kind === "swarm_worktree_transfer"
      ) {
        setTransfer(Number("count" in error.data && error.data.count));
        return;
      }
      const confirmData = parseWorktreeConfirmError(error);
      if (confirmData) {
        setDirtyConfirm(confirmData);
        setDeleteBranchToo(false);
        return;
      }
      toast.error(
        t("session.delete_failed", {
          error: error instanceof Error ? error.message : String(error),
        }),
      );
    } finally {
      setBusy(false);
    }
  };

  return (
    <AlertDialog open={target !== null} onOpenChange={(open) => !open && !busy && close()}>
      <AlertDialogContent className="rounded-2xl border-0 shadow-[var(--elevation-dialog)]">
        <AlertDialogHeader>
          <AlertDialogTitle>
            {dirtyConfirm ? t("wt.del_dirty_title") : t("hd.delete")}
          </AlertDialogTitle>
          <AlertDialogDescription className="break-words">
            {dirtyConfirm
              ? t("wt.del_dirty_desc", {
                  dirty: dirtyConfirm.dirtyFiles,
                  ahead: dirtyConfirm.ahead,
                })
              : t("session.delete_description", {
                  title: displayTarget?.title || t("session.new_title"),
                })}
          </AlertDialogDescription>
        </AlertDialogHeader>
        {transfer > 0 && (
          <p className="text-ui text-warn">{t("wt.swarm_transfer", { n: transfer })}</p>
        )}

        {dirtyConfirm ? (
          <div className="space-y-2.5 rounded-xl bg-warn/10 p-3 text-xs">
            <div className="flex items-start gap-2 text-warn">
              <AlertTriangleIcon className="mt-0.5 size-4 shrink-0" />
              <span className="font-mono break-all">
                {dirtyConfirm.branch || sessionInfo?.worktree?.branch}
              </span>
            </div>
            {!dirtyConfirm.merged && dirtyConfirm.ahead > 0 && (
              <label className="flex cursor-pointer items-center gap-2 text-foreground">
                <input
                  type="checkbox"
                  checked={deleteBranchToo}
                  onChange={(e) => setDeleteBranchToo(e.target.checked)}
                  className="size-3.5 accent-destructive"
                />
                <span>{t("wt.delete_branch_also")}</span>
              </label>
            )}
          </div>
        ) : (
          hasManagedActiveWt && (
            <div className="rounded-xl bg-accent/55 px-3 py-2.5 text-xs">
              {sharedByOthers ? (
                <p className="text-muted-foreground">{t("wt.del_shared_note")}</p>
              ) : (
                <label className="flex cursor-pointer items-center gap-2 text-foreground">
                  <input
                    type="checkbox"
                    checked={cleanWorktree}
                    onChange={(e) => setCleanWorktree(e.target.checked)}
                    className="size-3.5 accent-brand"
                  />
                  <span>{t("wt.del_clean_checkbox")}</span>
                </label>
              )}
            </div>
          )
        )}

        <AlertDialogFooter>
          <AlertDialogCancel disabled={busy}>{t("common.cancel")}</AlertDialogCancel>
          {transfer > 0 ? (
            <Button
              variant="destructive"
              disabled={busy}
              onClick={() => void runDelete("transfer_swarm")}
            >
              {t("wt.swarm_transfer_action")}
            </Button>
          ) : dirtyConfirm ? (
            <>
              <Button variant="secondary" disabled={busy} onClick={() => void runDelete("keep")}>
                {t("wt.del_keep_orphan")}
              </Button>
              <AlertDialogAction
                variant="destructive"
                disabled={busy}
                onClick={(event) => {
                  event.preventDefault();
                  void runDelete(deleteBranchToo ? "force_remove_with_branch" : "force_remove");
                }}
              >
                {t("wt.del_force_remove")}
              </AlertDialogAction>
            </>
          ) : (
            <AlertDialogAction
              variant="destructive"
              disabled={busy}
              onClick={(event) => {
                event.preventDefault();
                void runDelete();
              }}
            >
              {t("common.delete")}
            </AlertDialogAction>
          )}
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
