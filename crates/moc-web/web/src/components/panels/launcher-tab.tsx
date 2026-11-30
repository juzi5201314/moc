// 检查面板的「新标签页（Launcher）」：不在标签条中占位，打开实际标签或切换回已有标签后自动退出。
// 居中搜索框 + Panels（静态面板）+ 当前会话动态上下文（Subagents / Background Tasks / Modified Files）+ Tools（独立弹窗）。

import {
  ActivityIcon,
  FileSearchIcon,
  FlagIcon,
  FolderIcon,
  GitCompareArrowsIcon,
  GlobeIcon,
  LayersIcon,
  ListTodoIcon,
  type LucideIcon,
  MessagesSquareIcon,
  NetworkIcon,
  PenToolIcon,
  SearchIcon,
  SettingsIcon,
  SquareTerminalIcon,
  StethoscopeIcon,
  TerminalIcon,
  WrenchIcon,
} from "lucide-react";
import { type ReactNode, useMemo, useState } from "react";
import { DiffStat, diffStats, relativeToCwd } from "@/components/panels/diff-file";
import { aggregateSessionDiffs } from "@/components/panels/diff-panel";
import { FileTypeIcon } from "@/lib/file-icon";
import { type MsgKey, useT } from "@/lib/i18n";
import { openSessionSketch } from "@/lib/sketch-actions";
import { cn } from "@/lib/utils";
import type { AgentStatus, JobInfo } from "@/protocol/types";
import { type GroupId, usePanel } from "@/store/panel";
import { openAgentTab, openNewTerminalTab, openWorkflowRunsTab } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { openSettings, useUi } from "@/store/ui";

type StaticEntry = { id: string; label: MsgKey; hint: MsgKey; icon: LucideIcon; run: () => void };

type LauncherItem = {
  key: string;
  searchText: string;
  icon: ReactNode;
  title: string;
  subtitle?: string;
  trailing?: ReactNode;
  run: () => void;
};

type LauncherSection = {
  key: string;
  heading: string;
  items: LauncherItem[];
};

const AGENT_DOT: Record<AgentStatus, { dot: string; label: MsgKey }> = {
  queued: { dot: "bg-warn", label: "ag.queued" },
  running: { dot: "bg-brand animate-pulse", label: "ag.running" },
  idle: { dot: "bg-text-tertiary", label: "ag.idle" },
  completed: { dot: "bg-success", label: "ag.completed" },
  stopped: { dot: "bg-text-tertiary", label: "ag.stopped" },
  failed: { dot: "bg-destructive", label: "ag.failed" },
};

function jobTone(job: JobInfo): string {
  if (job.status === "running") return job.stalled ? "text-warn" : "text-brand";
  if (job.status === "exited" && job.exit_code === 0) return "text-success";
  return "text-destructive";
}

function panelEntries(sessionId: string, groupId: GroupId): StaticEntry[] {
  const panel = usePanel.getState();
  const ui = useUi.getState().set;
  return [
    {
      id: "quick-open",
      label: "nt.quick_open",
      hint: "nt.quick_open_hint",
      icon: FileSearchIcon,
      run: () => ui({ quickOpen: true }),
    },
    {
      id: "files",
      label: "insp.files",
      hint: "nt.files_hint",
      icon: FolderIcon,
      run: () => panel.setExplorer(sessionId, "files"),
    },
    {
      id: "terminal",
      label: "insp.terminal",
      hint: "nt.terminal_hint",
      icon: SquareTerminalIcon,
      run: () => void openNewTerminalTab(sessionId, undefined, { group: groupId }),
    },
    {
      id: "browser",
      label: "insp.browser",
      hint: "nt.browser_hint",
      icon: GlobeIcon,
      run: () => panel.openTab(sessionId, { kind: "browser" }, { group: groupId }),
    },
    {
      id: "changes",
      label: "insp.changes",
      hint: "nt.changes_hint",
      icon: GitCompareArrowsIcon,
      run: () => panel.openTab(sessionId, { kind: "changes" }, { group: groupId }),
    },
    {
      id: "btw",
      label: "insp.btw",
      hint: "nt.btw_hint",
      icon: MessagesSquareIcon,
      run: () => panel.openTab(sessionId, { kind: "btw" }, { group: groupId }),
    },
    {
      id: "jobs",
      label: "nt.jobs",
      hint: "nt.jobs_hint",
      icon: ListTodoIcon,
      run: () => panel.openTab(sessionId, { kind: "jobs" }, { group: groupId }),
    },
    {
      id: "workflows",
      label: "wfr.runs_title",
      hint: "nt.workflows_hint",
      icon: NetworkIcon,
      run: () => openWorkflowRunsTab(sessionId, groupId),
    },
  ];
}

function toolEntries(sessionId: string): StaticEntry[] {
  const ui = useUi.getState().set;
  return [
    {
      id: "sketch",
      label: "ac.draw_sketch",
      hint: "nt.sketch_hint",
      icon: PenToolIcon,
      run: () => openSessionSketch(sessionId),
    },
    {
      id: "context",
      label: "nt.context",
      hint: "nt.context_hint",
      icon: LayersIcon,
      run: () => ui({ contextDialog: sessionId }),
    },
    {
      id: "tools",
      label: "nt.tools_list",
      hint: "nt.tools_hint",
      icon: WrenchIcon,
      run: () => ui({ toolsSession: sessionId }),
    },
    {
      id: "features",
      label: "nt.features",
      hint: "nt.features_hint",
      icon: FlagIcon,
      run: () => ui({ features: true }),
    },
    {
      id: "doctor",
      label: "nt.doctor",
      hint: "nt.doctor_hint",
      icon: StethoscopeIcon,
      run: () => ui({ doctor: true }),
    },
    {
      id: "monitor",
      label: "nt.monitor",
      hint: "nt.monitor_hint",
      icon: ActivityIcon,
      run: () => ui({ monitor: true }),
    },
    {
      id: "settings",
      label: "nt.settings",
      hint: "nt.settings_hint",
      icon: SettingsIcon,
      run: () => openSettings(),
    },
  ];
}

export function LauncherTab({
  sessionId,
  groupId = "primary",
}: {
  sessionId: string;
  groupId?: GroupId;
}) {
  const t = useT();
  const [query, setQuery] = useState("");
  const isDraft = sessionId === "draft-session";
  const agentsMap = useTranscript((state) =>
    isDraft ? undefined : state.bySession[sessionId]?.agents,
  );
  const jobsMap = useTranscript((state) =>
    isDraft ? undefined : state.bySession[sessionId]?.jobs,
  );
  const diffs = useTranscript((state) => (isDraft ? undefined : state.bySession[sessionId]?.diffs));
  const cwd = useTranscript((state) =>
    isDraft ? undefined : state.bySession[sessionId]?.info.cwd,
  );

  const sections = useMemo<LauncherSection[]>(() => {
    const toStatic = (items: StaticEntry[]): LauncherItem[] =>
      items.map((item) => {
        const Icon = item.icon;
        const label = t(item.label);
        const hint = t(item.hint);
        return {
          key: item.id,
          searchText: `${label} ${hint} ${item.id}`.toLowerCase(),
          icon: <Icon className="size-4 shrink-0 text-muted-foreground" />,
          title: label,
          subtitle: hint,
          run: item.run,
        };
      });

    const all: LauncherSection[] = [
      { key: "panels", heading: t("nt.panels"), items: toStatic(panelEntries(sessionId, groupId)) },
    ];

    const agents = Object.values(agentsMap ?? {}).toSorted(
      (left, right) => right.updated_at_ms - left.updated_at_ms,
    );
    if (agents.length > 0) {
      all.push({
        key: "subagents",
        heading: t("nt.subagents_n", { n: agents.length }),
        items: agents.map((agent) => {
          const style = AGENT_DOT[agent.status];
          const title = agent.title || agent.id;
          return {
            key: `agent:${agent.id}`,
            searchText: `${title} ${agent.id} ${agent.preset ?? ""} subagent`.toLowerCase(),
            icon: (
              <span className="flex size-4 shrink-0 items-center justify-center">
                <span className={cn("size-1.5 rounded-full", style.dot)} />
              </span>
            ),
            title,
            trailing: (
              <span className="shrink-0 text-2xs text-text-tertiary">{t(style.label)}</span>
            ),
            run: () => openAgentTab(sessionId, agent.id, false, groupId),
          };
        }),
      });
    }

    const jobs = Object.values(jobsMap ?? {}).toSorted((left, right) => {
      const leftLive = left.status === "running" ? 1 : 0;
      const rightLive = right.status === "running" ? 1 : 0;
      return rightLive - leftLive || right.started_at_ms - left.started_at_ms;
    });
    if (jobs.length > 0) {
      all.push({
        key: "bg-tasks",
        heading: t("nt.bg_tasks_n", { n: jobs.length }),
        items: jobs.map((job) => {
          const cmd = job.command.split("\n", 1)[0] || job.job_id;
          return {
            key: `job:${job.job_id}`,
            searchText: `${cmd} ${job.job_id} job task`.toLowerCase(),
            icon: <TerminalIcon className={cn("size-3.5 shrink-0", jobTone(job))} />,
            title: cmd,
            trailing: (
              <span className="shrink-0 font-mono text-2xs text-text-tertiary">{job.job_id}</span>
            ),
            run: () =>
              usePanel
                .getState()
                .openTab(sessionId, { kind: "jobs" }, { group: groupId, preview: false }),
          };
        }),
      });
    }

    const modifiedFiles = aggregateSessionDiffs(diffs);
    if (modifiedFiles.length > 0) {
      all.push({
        key: "modified-files",
        heading: t("nt.modified_files_n", { n: modifiedFiles.length }),
        items: modifiedFiles.map((file) => {
          const rel = relativeToCwd(file.path, cwd);
          const slash = Math.max(rel.lastIndexOf("/"), rel.lastIndexOf("\\"));
          const dir = slash >= 0 ? rel.slice(0, slash) : "";
          const name = slash >= 0 ? rel.slice(slash + 1) : rel;
          const stats = diffStats(file);
          return {
            key: `diff:${file.path}`,
            searchText: `${name} ${rel} diff modified`.toLowerCase(),
            icon: <FileTypeIcon name={name} className="size-3.5 shrink-0" />,
            title: name,
            subtitle: dir || undefined,
            trailing: <DiffStat {...stats} />,
            run: () =>
              usePanel
                .getState()
                .openTab(
                  sessionId,
                  { kind: "diff", path: file.path },
                  { group: groupId, preview: false },
                ),
          };
        }),
      });
    }

    all.push({ key: "tools", heading: t("nt.tools"), items: toStatic(toolEntries(sessionId)) });

    const needle = query.trim().toLowerCase();
    if (!needle) return all;
    return all
      .map((section) => ({
        ...section,
        items: section.items.filter((item) => item.searchText.includes(needle)),
      }))
      .filter((section) => section.items.length > 0);
  }, [agentsMap, jobsMap, diffs, cwd, query, sessionId, groupId, t]);

  return (
    <div className="min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto flex w-full max-w-md flex-col gap-4 px-4 py-5">
        <label className="flex h-10 items-center gap-2.5 rounded-xl bg-card px-3.5 shadow-[var(--elevation-composer-inset)]">
          <SearchIcon className="size-4 shrink-0 text-text-tertiary" />
          <input
            // biome-ignore lint/a11y/noAutofocus: 新标签页的唯一主操作就是搜索
            autoFocus
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.nativeEvent.isComposing) return;
              if (event.key === "Escape") {
                event.preventDefault();
                if (query) setQuery("");
                else usePanel.getState().closeLauncher(sessionId, groupId);
                return;
              }
              if (event.key !== "Enter") return;
              event.preventDefault();
              const first = sections[0]?.items[0];
              // 等本次按键结束再开弹窗或新标签，避免 Enter 落到刚获焦的按钮上。
              if (first) setTimeout(first.run, 0);
            }}
            placeholder={t("nt.ph")}
            aria-label={t("nt.ph")}
            className="min-w-0 flex-1 bg-transparent text-ui text-foreground outline-none placeholder:text-text-tertiary"
          />
        </label>
        {sections.length === 0 ? (
          <p className="text-center text-ui text-text-tertiary">{t("nt.empty")}</p>
        ) : (
          sections.map((section) => (
            <section key={section.key} className="flex flex-col">
              <h3 className="px-2 pb-1.5 text-xs font-medium text-text-tertiary">
                {section.heading}
              </h3>
              {section.items.map((item) => (
                <button
                  key={item.key}
                  type="button"
                  onClick={item.run}
                  className="group/entry flex h-8 items-center gap-2.5 rounded-md px-2 text-left text-ui text-foreground transition-colors hover:bg-surface-hover focus-visible:bg-surface-hover focus-visible:outline-none"
                >
                  {item.icon}
                  <span className="min-w-0 truncate">{item.title}</span>
                  {item.subtitle && (
                    <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary group-hover/entry:text-muted-foreground group-focus-visible/entry:text-muted-foreground">
                      {item.subtitle}
                    </span>
                  )}
                  {item.trailing && <span className="ml-auto shrink-0">{item.trailing}</span>}
                </button>
              ))}
            </section>
          ))
        )}
      </div>
    </div>
  );
}
