import {
  AlertTriangleIcon,
  CheckCircle2Icon,
  GitBranchIcon,
  GitForkIcon,
  HardDriveIcon,
  Loader2Icon,
  LockIcon,
  RefreshCwIcon,
  Settings2Icon,
  SparklesIcon,
  Trash2Icon,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { toast } from "sonner";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import type { WorktreeEntry } from "@/protocol/types";
import { openSession } from "@/store/lifecycle";
import { workspaceName } from "@/store/sessions";
import { openSettings, useUi } from "@/store/ui";
import { dirtyFileCount, formatWorktreeBytes, useWorktrees } from "@/store/worktrees";
import { SwarmWorktrees } from "./swarm-worktrees";

type Scope = "repo" | "all";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function WorktreesDialog() {
  const t = useT();
  const modal = useUi((state) => state.worktrees);
  const entries = useWorktrees((state) => state.entries);
  const totalDiskBytes = useWorktrees((state) => state.totalDiskBytes);
  const cowSupported = useWorktrees((state) => state.cowSupported);
  const fsLabel = useWorktrees((state) => state.fsLabel);
  const warnings = useWorktrees((state) => state.warnings);
  const loading = useWorktrees((state) => state.loading);
  const error = useWorktrees((state) => state.error);

  const [scope, setScope] = useState<Scope>(modal.cwd ? "repo" : "all");
  const [busyId, setBusyId] = useState<string | null>(null);
  const [gcBusy, setGcBusy] = useState(false);
  const [confirmEntry, setConfirmEntry] = useState<WorktreeEntry | null>(null);
  const [deleteBranchToo, setDeleteBranchToo] = useState(false);

  const close = () => {
    setConfirmEntry(null);
    useWorktrees.getState().dismissSweep();
    useUi.getState().set({ worktrees: { open: false } });
  };

  useEffect(() => {
    if (!modal.open) return;
    setScope(modal.cwd ? "repo" : "all");
  }, [modal.open, modal.cwd]);

  const reload = useCallback(
    (nextScope: Scope) => {
      const allRepos = nextScope === "all" || !modal.cwd;
      void useWorktrees.getState().refresh(modal.cwd, allRepos);
    },
    [modal.cwd],
  );

  useEffect(() => {
    if (!modal.open) return;
    reload(scope);
  }, [modal.open, scope, reload]);

  const handleRunGc = async () => {
    if (gcBusy) return;
    setGcBusy(true);
    try {
      const allRepos = scope === "all" || !modal.cwd;
      const res = await useWorktrees.getState().runGc(modal.cwd, allRepos);
      const removedIds = res.removed_ids ?? [];
      if (removedIds.length > 0) {
        toast.success(
          t("wt.gc_done", {
            cleaned: removedIds.length,
            freed: formatWorktreeBytes(res.freed_bytes),
          }),
        );
      } else {
        toast.info(t("wt.gc_none"));
      }
    } catch (err) {
      toast.error(t("wt.action_failed", { error: errorText(err) }));
    } finally {
      setGcBusy(false);
    }
  };

  const handleRemove = async (
    entry: WorktreeEntry,
    force: boolean,
    deleteBranch: boolean,
    preserveBranch = false,
  ) => {
    if (busyId) return;
    setBusyId(entry.id);
    try {
      await useWorktrees
        .getState()
        .removeWorktree(entry.repo_root, entry.id, force, deleteBranch, preserveBranch);
      setConfirmEntry(null);
      setDeleteBranchToo(false);
      toast.success(t("wt.removed_toast"));
    } catch (err) {
      toast.error(t("wt.action_failed", { error: errorText(err) }));
    } finally {
      setBusyId(null);
    }
  };

  const requestRemove = (entry: WorktreeEntry) => {
    const dirtyCount = dirtyFileCount(entry.status);
    const needsForce = dirtyCount > 0 || (!entry.merged && entry.ahead > 0);
    if (needsForce) {
      setDeleteBranchToo(false);
      setConfirmEntry(entry);
    } else {
      void handleRemove(entry, false, false);
    }
  };

  const openLinkedSession = (sessionId: string) => {
    close();
    void openSession(sessionId);
  };

  return (
    <Dialog open={modal.open} onOpenChange={(next) => !next && close()}>
      <DialogContent className="flex max-h-[85dvh] flex-col gap-0 overflow-hidden rounded-2xl border-0 p-0 shadow-[var(--elevation-dialog)] sm:max-w-2xl">
        <DialogHeader className="shrink-0 space-y-2 border-b border-border-subtle px-4 py-3.5 sm:px-5 sm:py-4">
          <div className="flex items-center justify-between gap-2 pr-9">
            <DialogTitle className="flex items-center gap-2 text-base">
              <GitForkIcon className="size-4 text-muted-foreground" />
              <span>{t("wt.title")}</span>
            </DialogTitle>
            <div className="flex items-center gap-1.5">
              <Button
                size="xs"
                variant="ghost"
                className="gap-1 text-muted-foreground"
                onClick={() => {
                  close();
                  openSettings("worktrees");
                }}
              >
                <Settings2Icon className="size-3.5" />
                {t("sb.settings")}
              </Button>
              <Button
                size="xs"
                variant="ghost"
                disabled={loading}
                onClick={() => reload(scope)}
                aria-label={t("common.retry")}
              >
                <RefreshCwIcon className={loading ? "size-3.5 animate-spin" : "size-3.5"} />
              </Button>
            </div>
          </div>
          <DialogDescription className="flex flex-wrap items-center justify-between gap-2 text-xs">
            <span className="flex flex-wrap items-center gap-2">
              {modal.cwd && (
                <SegmentedControl<Scope>
                  size="xs"
                  value={scope}
                  onChange={setScope}
                  options={[
                    { value: "repo", label: t("wt.scope_repo") },
                    { value: "all", label: t("wt.scope_all") },
                  ]}
                />
              )}
              <span className="inline-flex items-center gap-1 tabular-nums text-muted-foreground">
                <HardDriveIcon className="size-3.5 text-text-tertiary" />
                {entries.length} · {formatWorktreeBytes(totalDiskBytes)}
              </span>
              {cowSupported !== null && (
                <Badge variant={cowSupported ? "brand" : "secondary"} className="gap-1">
                  <SparklesIcon className="size-3" />
                  {cowSupported ? t("wt.cow_supported") : t("wt.cow_fallback")}
                  {cowSupported && fsLabel ? ` (${fsLabel})` : ""}
                </Badge>
              )}
            </span>
            <Button
              size="xs"
              variant="secondary"
              disabled={gcBusy || !warnings?.cleanable_count}
              onClick={() => void handleRunGc()}
              className="gap-1.5"
            >
              {gcBusy ? (
                <Loader2Icon className="size-3 animate-spin" />
              ) : (
                <CheckCircle2Icon className="size-3" />
              )}
              {t("wt.gc_clean")}
            </Button>
          </DialogDescription>
        </DialogHeader>

        {warnings &&
          (warnings.repo_count_exceeded || warnings.disk_exceeded || warnings.orphan_count > 0) && (
            <div className="shrink-0 space-y-1 border-b border-border-subtle bg-warn/10 px-5 py-2.5 text-xs text-warn">
              {warnings.repo_count_exceeded && (
                <div className="flex items-center gap-1.5">
                  <AlertTriangleIcon className="size-3.5 shrink-0" />
                  <span>{t("wt.warn_count", { n: warnings.repo_count })}</span>
                </div>
              )}
              {warnings.disk_exceeded && (
                <div className="flex items-center gap-1.5">
                  <AlertTriangleIcon className="size-3.5 shrink-0" />
                  <span>
                    {t("wt.warn_disk", { size: formatWorktreeBytes(warnings.total_disk_bytes) })}
                  </span>
                </div>
              )}
              {warnings.orphan_count > 0 && (
                <div className="flex items-center gap-1.5">
                  <AlertTriangleIcon className="size-3.5 shrink-0" />
                  <span>{t("wt.warn_orphans", { n: warnings.orphan_count })}</span>
                </div>
              )}
            </div>
          )}

        {confirmEntry && (
          <div className="shrink-0 space-y-2.5 border-b border-border-subtle bg-destructive/5 px-5 py-3 text-xs">
            <div className="flex items-start gap-2">
              <AlertTriangleIcon className="mt-0.5 size-4 shrink-0 text-destructive" />
              <div className="min-w-0 flex-1 space-y-1">
                <div className="font-medium text-foreground">
                  {confirmEntry.branch} — {t("wt.confirm_dirty_remove")}
                </div>
                <div className="text-muted-foreground">
                  {t("wt.del_dirty_desc", {
                    dirty: dirtyFileCount(confirmEntry.status),
                    ahead: confirmEntry.ahead,
                  })}
                </div>
                {!confirmEntry.merged && confirmEntry.ahead > 0 && (
                  <label className="mt-1.5 flex cursor-pointer items-center gap-2 text-foreground">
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
            </div>
            <div className="flex items-center justify-end gap-2">
              <Button
                size="xs"
                variant="ghost"
                disabled={busyId === confirmEntry.id}
                onClick={() => setConfirmEntry(null)}
              >
                {t("common.cancel")}
              </Button>
              <Button
                size="xs"
                variant="destructive"
                disabled={busyId === confirmEntry.id}
                onClick={() => void handleRemove(confirmEntry, true, deleteBranchToo)}
              >
                {t("wt.force_remove")}
              </Button>
            </div>
          </div>
        )}

        <div className="min-h-0 flex-1 overflow-y-auto px-5 py-3">
          <SwarmWorktrees entries={entries} />
          {loading && entries.length === 0 ? (
            <div className="flex items-center justify-center gap-2 py-10 text-xs text-muted-foreground">
              <Loader2Icon className="size-4 animate-spin" />
              <span>{t("common.loading")}</span>
            </div>
          ) : error ? (
            <div className="py-8 text-center text-xs text-destructive">{error}</div>
          ) : entries.length === 0 ? (
            <div className="py-10 text-center text-xs text-text-tertiary">{t("wt.empty")}</div>
          ) : (
            <div className="space-y-2.5">
              {entries.map((entry) => {
                if (entry.swarm) return null;
                const isBusy = busyId === entry.id;
                const dirtyCount = dirtyFileCount(entry.status);
                const needsForce = dirtyCount > 0 || (!entry.merged && entry.ahead > 0);
                return (
                  <div
                    key={entry.id}
                    className="rounded-xl bg-surface-subtle p-3.5 ring-1 ring-inset ring-border-subtle"
                  >
                    <div className="flex items-start justify-between gap-3">
                      <div className="min-w-0 flex-1 space-y-1">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <GitBranchIcon className="size-3.5 shrink-0 text-brand" />
                          <span className="truncate font-mono text-xs font-medium text-foreground">
                            {entry.branch}
                          </span>
                          <span className="font-mono text-2xs text-text-tertiary">
                            ({t("wt.base_ref", { branch: entry.base_branch })})
                          </span>
                          {entry.locked && (
                            <Badge variant="brand" className="gap-1">
                              <LockIcon className="size-2.5" />
                              {t("wt.locked")}
                            </Badge>
                          )}
                          {entry.orphan && <Badge variant="warn">{t("wt.orphan")}</Badge>}
                          {entry.merged && <Badge variant="success">{t("wt.merged")}</Badge>}
                          {entry.cleanup_error ? (
                            <Badge variant="warn">{t("wt.unknown")}</Badge>
                          ) : dirtyCount > 0 ? (
                            <Badge variant="warn">{t("wt.dirty_files", { n: dirtyCount })}</Badge>
                          ) : (
                            <Badge variant="secondary">{t("wt.clean")}</Badge>
                          )}
                          {entry.ahead > 0 && (
                            <Badge variant="secondary" className="tabular-nums">
                              {t("wt.ahead", { n: entry.ahead })}
                            </Badge>
                          )}
                          {entry.behind > 0 && (
                            <Badge variant="secondary" className="tabular-nums">
                              {t("wt.behind", { n: entry.behind })}
                            </Badge>
                          )}
                        </div>
                        <div className="flex flex-wrap items-center gap-x-3 gap-y-0.5 text-2xs text-text-tertiary">
                          <span className="font-medium text-muted-foreground">
                            {workspaceName(entry.repo_root)}
                          </span>
                          <span className="truncate font-mono" title={entry.path}>
                            {entry.path}
                          </span>
                          <span className="tabular-nums">
                            {formatWorktreeBytes(entry.disk_bytes)}
                          </span>
                        </div>
                        {entry.cleanup_error && (
                          <p className="break-words text-xs text-warn">{entry.cleanup_error}</p>
                        )}
                      </div>
                      <div className="flex flex-wrap justify-end gap-1">
                        <Button
                          size="xs"
                          variant="ghost"
                          disabled={isBusy}
                          onClick={() =>
                            void useWorktrees
                              .getState()
                              .setKeep(entry, !entry.kept)
                              .catch((err) =>
                                toast.error(t("wt.action_failed", { error: errorText(err) })),
                              )
                          }
                        >
                          {entry.kept ? t("wt.resume_gc") : t("wt.keep_tree")}
                        </Button>
                        {entry.can_release && !entry.locked && entry.ahead > 0 && !entry.merged && (
                          <Button
                            size="xs"
                            variant="secondary"
                            disabled={isBusy}
                            onClick={() => void handleRemove(entry, false, false, true)}
                          >
                            {t("wt.keep_branch")}
                          </Button>
                        )}
                        <Button
                          size="xs"
                          variant={needsForce ? "ghost" : "secondary"}
                          disabled={
                            isBusy ||
                            entry.locked ||
                            Boolean(entry.cleanup_error && !entry.can_release)
                          }
                          onClick={() => requestRemove(entry)}
                          className="shrink-0 gap-1"
                        >
                          {isBusy ? (
                            <Loader2Icon className="size-3 animate-spin" />
                          ) : (
                            <Trash2Icon className="size-3" />
                          )}
                          {needsForce ? t("wt.force_remove") : t("wt.remove")}
                        </Button>
                      </div>
                    </div>

                    <div className="mt-2 flex flex-wrap items-center gap-1.5">
                      {(entry.sessions ?? []).length === 0 ? (
                        <span className="text-2xs text-text-tertiary">{t("wt.no_sessions")}</span>
                      ) : (
                        (entry.sessions ?? []).map((s) => (
                          <button
                            key={s.session_id}
                            type="button"
                            onClick={() => openLinkedSession(s.session_id)}
                            className="inline-flex max-w-[14rem] items-center gap-1 truncate rounded-md bg-accent/70 px-2 py-0.5 text-2xs text-foreground transition-colors hover:bg-accent"
                            title={s.title || s.session_id}
                          >
                            <span className="truncate">{s.title || s.session_id}</span>
                          </button>
                        ))
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}
