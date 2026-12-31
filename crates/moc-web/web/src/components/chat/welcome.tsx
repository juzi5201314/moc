// 新会话欢迎页：品牌标题 + 内嵌输入框 + 工作目录选择。

import {
  CheckIcon,
  ChevronDownIcon,
  FolderOpenIcon,
  FolderPlusIcon,
  Loader2Icon,
} from "lucide-react";
import { MocLogo, MocWordmark } from "@/components/common/moc-logo";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { useConnection } from "@/store/connection";
import { setDraftCwd } from "@/store/lifecycle";
import { usePrefs } from "@/store/prefs";
import { allSessions, useSessions, workspaceKey, workspaceName } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { useWorktrees } from "@/store/worktrees";
import { ComposerBar } from "./composer-bar";
import { GitBranchPicker } from "./git-branch-picker";
import { InspectorToggle, SidebarReveal } from "./session-header";
import { SessionStatusPopover } from "./session-status-popover";

function WorkspaceSwitch({ sessionId }: { sessionId: string }) {
  const t = useT();
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd ?? "");
  const workspaces = usePrefs((state) => state.workspaces);
  const defaultWorkspace = useConnection((state) => state.config?.default_workspace);
  const list = useSessions((state) => state.list);
  const extra = useSessions((state) => state.extra);
  const isDraft = sessionId === "draft-session";

  // 手动添加的目录在前，其后为内置工作区与会话所属主仓库目录。
  const dirs = [
    ...new Set([
      ...workspaces,
      ...(defaultWorkspace ? [defaultWorkspace] : []),
      ...allSessions({ list, extra }).map((session) => workspaceKey(session)),
    ]),
  ].filter(Boolean);

  const addDirectory = () =>
    useUi.getState().set({
      folderPicker: {
        open: true,
        start: cwd || undefined,
        onPick: (path) => {
          usePrefs.getState().addWorkspace(path);
          setDraftCwd(path);
        },
      },
    });

  return (
    <div className="flex min-w-0 flex-1 items-center gap-1 text-ui text-muted-foreground">
      <DropdownMenu>
        <DropdownMenuTrigger asChild disabled={!isDraft}>
          <button
            type="button"
            className="group/ws-switch inline-flex h-8 min-w-0 items-center gap-1.5 rounded-lg px-2.5 transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none data-[state=open]:bg-accent @max-sm/welcome:px-1"
            title={cwd}
          >
            <FolderOpenIcon className="size-3.5 shrink-0" />
            <span className="max-w-[min(48vw,360px)] truncate font-medium text-foreground">
              {cwd ? workspaceName(cwd) : t("wel.pick_dir")}
            </span>
            {isDraft && (
              <ChevronDownIcon className="size-3 shrink-0 opacity-60 transition-transform duration-150 group-data-[state=open]/ws-switch:rotate-180 @max-sm/welcome:hidden" />
            )}
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="start"
          className="w-80 max-w-[var(--radix-dropdown-menu-content-available-width)] p-1"
        >
          <DropdownMenuLabel className="px-2 py-1.5 text-2xs font-medium text-text-tertiary">
            {t("wel.dirs")}
          </DropdownMenuLabel>
          <div className="max-h-72 overflow-y-auto">
            {dirs.map((dir) => (
              <DropdownMenuItem
                key={dir}
                onSelect={() => setDraftCwd(dir)}
                className="gap-2.5 rounded-lg px-2 py-1.5"
              >
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-ui text-foreground">{workspaceName(dir)}</span>
                  <span className="truncate font-mono text-2xs text-text-tertiary">{dir}</span>
                </span>
                <CheckIcon
                  className={cn("size-4 text-muted-foreground", dir !== cwd && "invisible")}
                />
              </DropdownMenuItem>
            ))}
          </div>
          {dirs.length > 0 && <DropdownMenuSeparator />}
          <DropdownMenuItem onSelect={addDirectory} className="gap-2.5 rounded-lg px-2 py-1.5">
            <FolderPlusIcon className="size-4" />
            <span className="text-ui">{t("wel.open_other")}</span>
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <GitBranchPicker cwd={cwd || undefined} variant="welcome" />
    </div>
  );
}

export function WelcomeView({ sessionId }: { sessionId: string }) {
  const t = useT();
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd ?? "");
  const creatingWorktree = useWorktrees((state) => state.creatingDraft);
  return (
    <div className="flex h-full min-h-0 flex-1 flex-col">
      <header className="flex h-12 shrink-0 items-center gap-2 px-3">
        <SidebarReveal />
        <div className="ml-auto">
          <InspectorToggle sessionId={sessionId} />
        </div>
      </header>
      <div className="flex min-h-0 flex-1 flex-col-reverse items-center overflow-y-auto px-4 pt-4 pb-4 sm:px-6 sm:pb-16">
        <div className="my-auto flex w-full max-w-[688px] shrink-0 flex-col">
          <h1 className="mb-4 flex items-center gap-2.5 px-1 text-foreground select-none">
            <MocLogo className="size-7" />
            <MocWordmark className="h-7" />
            <span className="sr-only">moc</span>
          </h1>
          <ComposerBar sessionId={sessionId} inline />
          <div className="@container/welcome mt-1 flex items-center gap-2 px-1">
            <WorkspaceSwitch sessionId={sessionId} />
            <SessionStatusPopover sessionId={sessionId} cwd={cwd} side="bottom" variant="welcome" />
          </div>
          {creatingWorktree && (
            <div className="mt-2 flex items-center gap-2 rounded-lg bg-accent/60 px-3 py-2 text-xs text-muted-foreground">
              <Loader2Icon className="size-3.5 shrink-0 animate-spin text-brand" />
              <span>{t("wt.creating")}</span>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
