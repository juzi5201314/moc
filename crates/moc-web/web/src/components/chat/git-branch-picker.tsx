// Git 分支选择器：欢迎页与会话顶栏共用。
// 支持搜索本地/远程分支、输入新名一键创建并切换、worktree 占用与进行中操作阻断提示，
// 以及脏工作区 / 覆盖冲突 / detached HEAD / 未保存编辑器草稿的统一确认弹窗。

import {
  AlertTriangleIcon,
  ArrowLeftIcon,
  CheckIcon,
  ChevronDownIcon,
  GitBranchIcon,
  GitForkIcon,
  Loader2Icon,
  PlusIcon,
  XIcon,
} from "lucide-react";
import { useCallback, useId, useMemo, useState } from "react";
import { toast } from "sonner";
import { useFrozenValue } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import {
  Command,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
} from "@/components/ui/command";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { type t as translateFn, useT } from "@/lib/i18n";
import { applySwitchedBranch, formatGitBranchLabel, useGitBranch } from "@/lib/use-git-branch";
import { useMobile, useTouchInput } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type {
  GitOperation,
  GitSwitchDirtyPolicy,
  GitWorktreeStatus,
  WorkspaceGitBranchesResult,
  WorkspaceGitSwitchResult,
  WorktreeOpenConfirmation,
} from "@/protocol/types";
import { dirtyEditorFilesForRepo, refreshRepoFiles } from "@/store/files";
import { setDraftWorktree } from "@/store/lifecycle";
import { useSessions, workspaceName } from "@/store/sessions";
import { useWorktrees } from "@/store/worktrees";
import { SessionWorktreeDialog, type WorktreeReview } from "./session-worktree-dialog";

type PendingConfirm = {
  target: { branch: string; remote: boolean };
  status: GitWorktreeStatus;
  dirtyFiles: string[];
  detached: boolean;
  overwriteConflict: boolean;
  conflictFiles: string[];
  unsavedEditorFiles: string[];
};

type WorktreeDraftStep = {
  baseBranch: string;
  remote: boolean;
  isCurrent: boolean;
};

const EMPTY_STATUS: GitWorktreeStatus = {
  staged: 0,
  unstaged: 0,
  untracked: 0,
  conflicted: 0,
};

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function hasDirtyChanges(status: GitWorktreeStatus): boolean {
  return status.staged > 0 || status.unstaged > 0 || status.untracked > 0;
}

function formatDirtySummary(t: typeof translateFn, status: GitWorktreeStatus): string {
  const parts: string[] = [];
  if (status.staged > 0) parts.push(t("git.stat_staged", { n: status.staged }));
  if (status.unstaged > 0) parts.push(t("git.stat_unstaged", { n: status.unstaged }));
  if (status.untracked > 0) parts.push(t("git.stat_untracked", { n: status.untracked }));
  return parts.join(" · ");
}

function operationName(op: GitOperation): string {
  return op === "cherry_pick" ? "cherry-pick" : op;
}

export function GitBranchPicker({
  cwd,
  variant,
  sessionId,
  disabled,
  disabledReason,
}: {
  cwd: string | undefined;
  variant: "welcome" | "header";
  sessionId?: string;
  disabled?: boolean;
  disabledReason?: string;
}) {
  const t = useT();
  const mobile = useMobile();
  const touch = useTouchInput();
  const wtBranchInputId = useId();
  const branchInfo = useGitBranch(cwd);
  const draftWorktree = useSessions((state) =>
    variant === "welcome" ? state.draftSession?.worktree : undefined,
  );
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [data, setData] = useState<WorkspaceGitBranchesResult | null>(null);
  const [switching, setSwitching] = useState(false);
  const [confirm, setConfirm] = useState<PendingConfirm | null>(null);
  const [wtStep, setWtStep] = useState<WorktreeDraftStep | null>(null);
  const [wtBranchName, setWtBranchName] = useState("");
  const [wtCarryDirty, setWtCarryDirty] = useState(false);
  const [wtReview, setWtReview] = useState<WorktreeReview | null>(null);

  const loadBranches = useCallback(async () => {
    if (!cwd) return;
    setLoading(true);
    setLoadError(null);
    try {
      const result = await rpc.call<WorkspaceGitBranchesResult>("workspace/git_branches", { cwd });
      setData(result);
    } catch (error) {
      setLoadError(errorText(error));
    } finally {
      setLoading(false);
    }
  }, [cwd]);

  const handleOpenChange = (next: boolean) => {
    if (next && disabled) return;
    setOpen(next);
    if (next) {
      setQuery("");
      setWtStep(null);
      setWtBranchName("");
      setWtCarryDirty(false);
      void loadBranches();
    }
  };

  const localBranches = data?.local ?? [];
  const remoteBranches = data?.remote ?? [];
  const trimmedQuery = query.trim();
  const lowerQuery = trimmedQuery.toLowerCase();

  const filteredLocal = useMemo(
    () =>
      lowerQuery
        ? localBranches.filter((item) => item.name.toLowerCase().includes(lowerQuery))
        : localBranches,
    [localBranches, lowerQuery],
  );
  const filteredRemote = useMemo(
    () =>
      lowerQuery
        ? remoteBranches.filter((item) => item.name.toLowerCase().includes(lowerQuery))
        : remoteBranches,
    [remoteBranches, lowerQuery],
  );

  const exactLocalExists = useMemo(
    () => localBranches.some((item) => item.name === trimmedQuery),
    [localBranches, trimmedQuery],
  );
  const displayConfirm = useFrozenValue(confirm);

  if (!branchInfo || !cwd) return null;

  const label = formatGitBranchLabel(branchInfo);
  const repoRoot = data?.root ?? branchInfo.root;
  const busySessions = data?.busy_sessions ?? [];
  const hardBlocked =
    busySessions.length > 0 || Boolean(data?.in_progress) || (data?.status.conflicted ?? 0) > 0;
  const dirtyNow = data ? hasDirtyChanges(data.status) : false;
  const canCreate = Boolean(trimmedQuery) && !exactLocalExists && !hardBlocked;
  const allowWorktreePick = (variant === "welcome" || !!sessionId) && !data?.unborn;

  const openWorktreeStep = (baseBranch: string, remote: boolean, isCurrent: boolean) => {
    setWtStep({ baseBranch, remote, isCurrent });
    setWtBranchName(
      draftWorktree && draftWorktree.baseBranch === baseBranch && draftWorktree.remote === remote
        ? (draftWorktree.branch ?? "")
        : "",
    );
    setWtCarryDirty(
      !remote && isCurrent && dirtyNow
        ? Boolean(draftWorktree?.baseBranch === baseBranch && draftWorktree?.carryDirty)
        : false,
    );
  };

  const commitWorktree = async (confirmation?: WorktreeOpenConfirmation) => {
    if (!wtStep || switching || disabled) return;
    const branch = wtBranchName.trim() || undefined;
    setOpen(false);
    if (variant === "welcome") {
      setDraftWorktree({
        baseBranch: wtStep.baseBranch,
        remote: wtStep.remote,
        branch,
        carryDirty: !wtStep.remote && wtStep.isCurrent && dirtyNow && wtCarryDirty,
      });
      setWtStep(null);
      return;
    }
    if (!sessionId) return;
    const unsaved = dirtyEditorFilesForRepo(cwd, repoRoot, sessionId);
    if (unsaved.length) {
      setWtReview({ unsaved });
      return;
    }
    setSwitching(true);
    try {
      const { openSessionWorktree } = useWorktrees.getState();
      const result = await openSessionWorktree(
        {
          session_id: sessionId,
          base_branch: wtStep.baseBranch,
          remote: wtStep.remote,
          branch,
          confirmation,
        },
        repoRoot ?? cwd,
      );
      if (result.outcome === "needs_confirmation") {
        setWtReview({ ...result, base: wtStep.baseBranch, refreshed: !!confirmation });
      } else {
        setWtReview(null);
        setWtStep(null);
        if (result.session.worktree?.status === "active") toast.success(t("wt.recreated_toast"));
      }
    } catch (error) {
      toast.error(t("wt.action_failed", { error: errorText(error) }));
    } finally {
      setSwitching(false);
    }
  };

  const executeSwitch = async (options: {
    branch: string;
    create: boolean;
    remote: boolean;
    dirty: GitSwitchDirtyPolicy;
  }) => {
    if (switching) return;
    const unsavedEditorFiles = options.create ? [] : dirtyEditorFilesForRepo(cwd, repoRoot);

    // 工作区干净且非 detached 时，若编辑器仍有未保存草稿，在首次触发时先行提醒。
    if (
      !options.create &&
      options.dirty === "check" &&
      unsavedEditorFiles.length > 0 &&
      !dirtyNow &&
      !data?.detached
    ) {
      setOpen(false);
      setConfirm({
        target: { branch: options.branch, remote: options.remote },
        status: data?.status ?? EMPTY_STATUS,
        dirtyFiles: [],
        detached: false,
        overwriteConflict: false,
        conflictFiles: [],
        unsavedEditorFiles,
      });
      return;
    }

    setSwitching(true);
    try {
      const result = await rpc.call<WorkspaceGitSwitchResult>("workspace/git_switch", {
        cwd,
        branch: options.branch,
        create: options.create,
        remote: options.remote,
        dirty: options.dirty,
      });

      if (result.outcome === "switched") {
        setOpen(false);
        setConfirm(null);
        applySwitchedBranch(cwd, repoRoot, result.branch);
        refreshRepoFiles(cwd, repoRoot);
        if (result.stash_message) {
          toast.success(t("git.switched_stashed", { branch: result.branch }), {
            description: t("git.stash_hint", { message: result.stash_message }),
          });
        } else if (result.created) {
          toast.success(t("git.created_switched", { branch: result.branch }));
        } else {
          toast.success(t("git.switched", { branch: result.branch }));
        }
        return;
      }

      if (result.outcome === "needs_confirmation") {
        setOpen(false);
        setConfirm({
          target: { branch: options.branch, remote: options.remote },
          status: result.status,
          dirtyFiles: result.dirty_files ?? [],
          detached: Boolean(result.detached),
          overwriteConflict: Boolean(result.overwrite_conflict),
          conflictFiles: result.conflict_files ?? [],
          unsavedEditorFiles,
        });
        return;
      }

      // Blocked
      setConfirm(null);
      toast.error(
        result.message,
        result.details?.length ? { description: result.details.join(" · ") } : undefined,
      );
      if (open) void loadBranches();
    } catch (error) {
      toast.error(t("git.switch_failed", { error: errorText(error) }));
    } finally {
      setSwitching(false);
    }
  };

  const worktreePillText = draftWorktree
    ? draftWorktree.branch
      ? t("wt.pill_label", { branch: draftWorktree.branch })
      : t("wt.pill_base", { branch: draftWorktree.baseBranch })
    : null;

  const triggerButton = (
    <button
      type="button"
      disabled={disabled || switching}
      aria-label={worktreePillText ?? t("git.switch_branch", { branch: label })}
      title={
        disabled && disabledReason
          ? disabledReason
          : (worktreePillText ?? t("git.switch_branch", { branch: label }))
      }
      className={cn(
        "group/git-branch inline-flex min-w-0 items-center transition-colors disabled:pointer-events-none @max-sm/welcome:px-1",
        draftWorktree
          ? "h-8 gap-1.5 rounded-lg bg-brand/10 px-2 text-brand hover:bg-brand/15 data-[state=open]:bg-brand/15"
          : variant === "welcome"
            ? "h-8 gap-1.5 rounded-lg px-2 text-text-tertiary hover:bg-accent hover:text-foreground data-[state=open]:bg-accent data-[state=open]:text-foreground"
            : "h-7 gap-1 rounded-md px-1.5 text-muted-foreground hover:bg-accent hover:text-foreground data-[state=open]:bg-accent data-[state=open]:text-foreground",
      )}
    >
      {switching ? (
        <Loader2Icon className="size-3.5 shrink-0 animate-spin" />
      ) : draftWorktree ? (
        <GitForkIcon className="size-3.5 shrink-0" />
      ) : (
        <GitBranchIcon className="size-3.5 shrink-0" />
      )}
      <span className="max-w-[200px] truncate font-mono text-xs">{worktreePillText ?? label}</span>
      {!disabled && (
        <ChevronDownIcon className="size-3 shrink-0 opacity-60 transition-transform duration-150 group-data-[state=open]/git-branch:rotate-180 @max-sm/welcome:hidden" />
      )}
    </button>
  );

  const confirmHasDirty = displayConfirm ? hasDirtyChanges(displayConfirm.status) : false;
  const confirmFiles = displayConfirm
    ? displayConfirm.overwriteConflict && displayConfirm.conflictFiles.length > 0
      ? displayConfirm.conflictFiles
      : displayConfirm.dirtyFiles
    : [];

  return (
    <>
      <span className="inline-flex min-w-0 items-center gap-0.5">
        <Popover open={open} onOpenChange={handleOpenChange}>
          {disabled && disabledReason ? (
            <Tooltip>
              <TooltipTrigger asChild>
                <span className="inline-flex min-w-0">{triggerButton}</span>
              </TooltipTrigger>
              <TooltipContent>{disabledReason}</TooltipContent>
            </Tooltip>
          ) : (
            <PopoverTrigger asChild>{triggerButton}</PopoverTrigger>
          )}

          <PopoverContent
            align="start"
            side="bottom"
            sideOffset={6}
            onOpenAutoFocus={(event) => {
              // 移动端与触屏打开分支菜单时不自动弹键盘，便于直接浏览和点选分支。
              if (mobile || touch) event.preventDefault();
            }}
            className="w-80 max-w-[calc(100vw-2rem)] overflow-hidden p-0"
          >
            {wtStep ? (
              <div className="space-y-3 p-3">
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => setWtStep(null)}
                    aria-label={t("common.back")}
                    className="flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                  >
                    <ArrowLeftIcon className="size-3.5" />
                  </button>
                  <GitForkIcon className="size-3.5 shrink-0 text-brand" />
                  <span className="min-w-0 flex-1 truncate font-mono text-xs font-medium text-foreground">
                    {t("wt.new_from_base", { base: wtStep.baseBranch })}
                  </span>
                </div>

                <div className="space-y-1.5">
                  <label
                    htmlFor={wtBranchInputId}
                    className="block text-2xs font-medium text-text-tertiary"
                  >
                    {t("wt.branch_label")}
                  </label>
                  <Input
                    id={wtBranchInputId}
                    autoFocus
                    value={wtBranchName}
                    onChange={(event) => setWtBranchName(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.nativeEvent.isComposing) return;
                      if (event.key === "Enter") {
                        event.preventDefault();
                        void commitWorktree();
                      }
                    }}
                    placeholder={t("wt.branch_placeholder")}
                    className="h-8 font-mono text-xs"
                  />
                </div>

                {variant === "header" && (
                  <p className="text-xs text-muted-foreground">{t("wt.continue_here")}</p>
                )}
                {variant === "welcome" && !wtStep.remote && wtStep.isCurrent && dirtyNow && (
                  <label className="flex cursor-pointer items-start gap-2 rounded-lg bg-accent/55 px-2.5 py-2 text-xs">
                    <input
                      type="checkbox"
                      checked={wtCarryDirty}
                      onChange={(event) => setWtCarryDirty(event.target.checked)}
                      className="mt-0.5 size-3.5 shrink-0 accent-brand"
                    />
                    <span className="min-w-0 space-y-0.5">
                      <span className="block font-medium text-foreground">
                        {t("wt.carry_dirty")}
                      </span>
                      <span className="block text-2xs text-muted-foreground">
                        {t("wt.carry_dirty_hint")}
                      </span>
                    </span>
                  </label>
                )}

                <div className="flex items-center justify-end gap-1.5 pt-0.5">
                  <Button size="xs" variant="ghost" onClick={() => setWtStep(null)}>
                    {t("common.cancel")}
                  </Button>
                  <Button
                    size="xs"
                    variant="default"
                    disabled={disabled || switching}
                    onClick={() => void commitWorktree()}
                  >
                    {t("wt.use_worktree")}
                  </Button>
                </div>
              </div>
            ) : (
              <Command shouldFilter={false}>
                <CommandInput
                  value={query}
                  onValueChange={setQuery}
                  placeholder={t("git.search_placeholder")}
                />

                {/* 硬阻断或游离头指针提示 */}
                {data && busySessions.length > 0 && (
                  <div className="flex items-start gap-2 border-b border-border-subtle bg-code/70 px-3 py-2 text-xs text-warn">
                    <AlertTriangleIcon className="mt-0.5 size-3.5 shrink-0" />
                    <span>
                      {t("git.blocked_busy", { sessions: busySessions.join(", ") })}
                      {allowWorktreePick && ` ${t("git.busy_worktree")}`}
                    </span>
                  </div>
                )}
                {data && busySessions.length === 0 && data.in_progress && (
                  <div className="flex items-start gap-2 border-b border-border-subtle bg-code/70 px-3 py-2 text-xs text-warn">
                    <AlertTriangleIcon className="mt-0.5 size-3.5 shrink-0" />
                    <span>{t("git.blocked_op", { op: operationName(data.in_progress) })}</span>
                  </div>
                )}
                {data &&
                  busySessions.length === 0 &&
                  !data.in_progress &&
                  data.status.conflicted > 0 && (
                    <div className="flex items-start gap-2 border-b border-border-subtle bg-code/70 px-3 py-2 text-xs text-warn">
                      <AlertTriangleIcon className="mt-0.5 size-3.5 shrink-0" />
                      <span>{t("git.blocked_conflicts", { n: data.status.conflicted })}</span>
                    </div>
                  )}
                {data && !hardBlocked && data.detached && (
                  <div className="border-b border-border-subtle bg-code/70 px-3 py-2 text-xs text-warn">
                    {t("git.detached_hint")}
                  </div>
                )}

                <CommandList className="max-h-72">
                  {loading && !data ? (
                    <div className="flex items-center justify-center gap-2 py-6 text-xs text-muted-foreground">
                      <Loader2Icon className="size-3.5 animate-spin" />
                      <span>{t("git.loading")}</span>
                    </div>
                  ) : loadError ? (
                    <div className="flex flex-col items-center gap-2 px-3 py-5 text-center text-xs text-muted-foreground">
                      <span className="text-destructive">
                        {t("git.load_failed", { error: loadError })}
                      </span>
                      <Button
                        size="xs"
                        variant="secondary"
                        className="h-7 rounded-lg px-2.5 text-xs"
                        onClick={() => void loadBranches()}
                      >
                        {t("git.retry")}
                      </Button>
                    </div>
                  ) : (
                    <>
                      {canCreate && (
                        <CommandGroup>
                          <CommandItem
                            value={`create:${trimmedQuery}`}
                            disabled={switching}
                            onSelect={() =>
                              void executeSwitch({
                                branch: trimmedQuery,
                                create: true,
                                remote: false,
                                dirty: "check",
                              })
                            }
                            className="items-start gap-2 py-1.5"
                          >
                            <PlusIcon className="mt-0.5 size-3.5 shrink-0" />
                            <span className="flex min-w-0 flex-1 flex-col">
                              <span className="truncate text-ui text-foreground">
                                {t("git.create_switch", { name: trimmedQuery })}
                              </span>
                              {dirtyNow && (
                                <span className="text-2xs text-text-tertiary">
                                  {t("git.create_carries_changes")}
                                </span>
                              )}
                            </span>
                          </CommandItem>
                        </CommandGroup>
                      )}

                      {canCreate && (filteredLocal.length > 0 || filteredRemote.length > 0) && (
                        <CommandSeparator />
                      )}

                      {filteredLocal.length > 0 && (
                        <CommandGroup heading={t("git.local")}>
                          {filteredLocal.map((entry) => {
                            const occupied = Boolean(entry.worktree_path);
                            const switchBlocked =
                              switching || occupied || (hardBlocked && !entry.current);
                            const itemDisabled = allowWorktreePick ? switching : switchBlocked;
                            return (
                              <CommandItem
                                key={`local:${entry.name}`}
                                value={`local:${entry.name}`}
                                disabled={itemDisabled}
                                title={
                                  entry.worktree_path
                                    ? t("git.in_worktree", { path: entry.worktree_path })
                                    : entry.name
                                }
                                onSelect={() => {
                                  if (entry.current) {
                                    setOpen(false);
                                    return;
                                  }
                                  if (switchBlocked) return;
                                  void executeSwitch({
                                    branch: entry.name,
                                    create: false,
                                    remote: false,
                                    dirty: "check",
                                  });
                                }}
                                className="group/branch-row gap-1.5 py-1.5"
                              >
                                <span
                                  className={cn(
                                    "min-w-0 flex-1 truncate font-mono text-xs",
                                    occupied ? "text-muted-foreground" : "text-foreground",
                                  )}
                                >
                                  {entry.name}
                                </span>
                                {entry.worktree_path && (
                                  <span className="max-w-[84px] shrink-0 truncate text-2xs text-text-tertiary">
                                    {workspaceName(entry.worktree_path)}
                                  </span>
                                )}
                                {entry.current && (
                                  <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" />
                                )}
                                {allowWorktreePick && (
                                  <button
                                    type="button"
                                    title={t("wt.open_in_new")}
                                    aria-label={`${t("wt.open_in_new")}: ${entry.name}`}
                                    onClick={(event) => {
                                      event.preventDefault();
                                      event.stopPropagation();
                                      openWorktreeStep(entry.name, false, Boolean(entry.current));
                                    }}
                                    className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded-md px-1.5 text-2xs font-medium text-muted-foreground transition-colors hover:bg-brand/15 hover:text-brand"
                                  >
                                    <GitForkIcon className="size-3" />
                                  </button>
                                )}
                              </CommandItem>
                            );
                          })}
                        </CommandGroup>
                      )}

                      {filteredLocal.length > 0 && filteredRemote.length > 0 && (
                        <CommandSeparator />
                      )}

                      {filteredRemote.length > 0 && (
                        <CommandGroup heading={t("git.remote")}>
                          {filteredRemote.map((entry) => {
                            const switchBlocked = switching || hardBlocked || Boolean(data?.unborn);
                            const itemDisabled = allowWorktreePick ? switching : switchBlocked;
                            return (
                              <CommandItem
                                key={`remote:${entry.name}`}
                                value={`remote:${entry.name}`}
                                disabled={itemDisabled}
                                title={entry.name}
                                onSelect={() => {
                                  if (switchBlocked) return;
                                  void executeSwitch({
                                    branch: entry.name,
                                    create: false,
                                    remote: true,
                                    dirty: "check",
                                  });
                                }}
                                className="group/branch-row gap-1.5 py-1.5"
                              >
                                <span className="min-w-0 flex-1 truncate font-mono text-xs text-foreground">
                                  {entry.name}
                                </span>
                                {entry.has_local && (
                                  <span className="shrink-0 text-2xs text-text-tertiary">
                                    {t("git.local_exists")}
                                  </span>
                                )}
                                {allowWorktreePick && (
                                  <button
                                    type="button"
                                    title={t("wt.open_in_new")}
                                    aria-label={`${t("wt.open_in_new")}: ${entry.name}`}
                                    onClick={(event) => {
                                      event.preventDefault();
                                      event.stopPropagation();
                                      openWorktreeStep(entry.name, true, false);
                                    }}
                                    className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded-md px-1.5 text-2xs font-medium text-muted-foreground transition-colors hover:bg-brand/15 hover:text-brand"
                                  >
                                    <GitForkIcon className="size-3" />
                                  </button>
                                )}
                              </CommandItem>
                            );
                          })}
                        </CommandGroup>
                      )}

                      {!canCreate && filteredLocal.length === 0 && filteredRemote.length === 0 && (
                        <div className="px-3 py-6 text-center text-xs text-text-tertiary">
                          {data?.unborn ? t("git.unborn_empty") : t("git.empty")}
                        </div>
                      )}
                    </>
                  )}
                </CommandList>

                {data && !hardBlocked && dirtyNow && (
                  <div className="border-t border-border-subtle px-3 py-1.5 text-2xs text-text-tertiary">
                    {t("git.dirty_summary", { summary: formatDirtySummary(t, data.status) })}
                  </div>
                )}
              </Command>
            )}
          </PopoverContent>
        </Popover>
        {draftWorktree && !disabled && (
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                type="button"
                aria-label={t("wt.clear_draft")}
                onClick={() => setDraftWorktree(undefined)}
                className="inline-flex size-6 shrink-0 items-center justify-center rounded-md text-brand/80 transition-colors hover:bg-brand/15 hover:text-brand"
              >
                <XIcon className="size-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent>{t("wt.clear_draft")}</TooltipContent>
          </Tooltip>
        )}
      </span>

      <SessionWorktreeDialog
        review={wtReview}
        busy={switching}
        disabled={disabled}
        onCancel={() => setWtReview(null)}
        onConfirm={(confirmation) => void commitWorktree(confirmation)}
      />

      <Dialog
        open={confirm !== null}
        onOpenChange={(next) => {
          if (!next && !switching) setConfirm(null);
        }}
      >
        <DialogContent showCloseButton={!switching}>
          <DialogHeader>
            <DialogTitle>
              {t("git.confirm_title", { branch: displayConfirm?.target.branch ?? "" })}
            </DialogTitle>
            <DialogDescription>
              {displayConfirm?.overwriteConflict
                ? t("git.confirm_conflict_desc", { branch: displayConfirm.target.branch })
                : confirmHasDirty && displayConfirm
                  ? t("git.confirm_dirty_desc", {
                      summary: formatDirtySummary(t, displayConfirm.status),
                    })
                  : displayConfirm?.detached
                    ? t("git.confirm_detached_desc")
                    : t("git.confirm_unsaved_desc")}
            </DialogDescription>
          </DialogHeader>

          {confirmFiles.length > 0 && (
            <ul className="max-h-40 space-y-1 overflow-y-auto rounded-xl bg-code px-3 py-2.5 font-mono text-xs text-foreground">
              {confirmFiles.map((file) => (
                <li key={file} className="truncate">
                  {file}
                </li>
              ))}
            </ul>
          )}

          {displayConfirm?.detached && confirmHasDirty && (
            <div className="rounded-lg bg-warn/10 px-3 py-2 text-xs text-warn">
              {t("git.detached_hint")}
            </div>
          )}

          {displayConfirm && displayConfirm.unsavedEditorFiles.length > 0 && (
            <div className="rounded-lg bg-warn/10 px-3 py-2 text-xs text-warn">
              {t("git.unsaved_warning", { files: displayConfirm.unsavedEditorFiles.join(", ") })}
            </div>
          )}

          <DialogFooter>
            <Button variant="ghost" disabled={switching} onClick={() => setConfirm(null)}>
              {t("common.cancel")}
            </Button>
            {displayConfirm && confirmHasDirty && !displayConfirm.overwriteConflict && (
              <Button
                variant="secondary"
                disabled={switching}
                onClick={() =>
                  confirm &&
                  void executeSwitch({
                    branch: confirm.target.branch,
                    create: false,
                    remote: confirm.target.remote,
                    dirty: "carry",
                  })
                }
              >
                {t("git.carry_changes")}
              </Button>
            )}
            {displayConfirm && (confirmHasDirty || displayConfirm.overwriteConflict) ? (
              <Button
                disabled={switching}
                onClick={() =>
                  confirm &&
                  void executeSwitch({
                    branch: confirm.target.branch,
                    create: false,
                    remote: confirm.target.remote,
                    dirty: "stash",
                  })
                }
              >
                {switching && <Loader2Icon className="size-3.5 animate-spin" />}
                {t("git.stash_and_switch")}
              </Button>
            ) : (
              displayConfirm && (
                <Button
                  disabled={switching}
                  onClick={() =>
                    confirm &&
                    void executeSwitch({
                      branch: confirm.target.branch,
                      create: false,
                      remote: confirm.target.remote,
                      dirty: "carry",
                    })
                  }
                >
                  {switching && <Loader2Icon className="size-3.5 animate-spin" />}
                  {t("git.switch_anyway")}
                </Button>
              )
            )}
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}
