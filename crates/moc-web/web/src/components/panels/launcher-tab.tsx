// 检查面板起始画布 / 新标签页（Launcher）：
// 兼任空白工作台首页与 `+` 新标签视图（不在标签条中占位）。
// 常态以极简分层呈现：居中搜索框 + 2 列高频工作台轻卡 + 次级动作行 + 按需会话上下文；
// 键入搜索词后切换为全量可过滤结果列表，回车直达，零功能丢失。

import {
  FileSearchIcon,
  FolderIcon,
  GitCompareArrowsIcon,
  GlobeIcon,
  ListTodoIcon,
  type LucideIcon,
  MessagesSquareIcon,
  NetworkIcon,
  PenToolIcon,
  SearchIcon,
  SquareTerminalIcon,
  TerminalIcon,
} from "lucide-react";
import { type ReactNode, useMemo, useState } from "react";
import { DiffStat, diffStats, relativeToCwd } from "@/components/panels/diff-file";
import { aggregateSessionDiffs } from "@/components/panels/diff-panel";
import { FileTypeIcon } from "@/lib/file-icon";
import { type MsgKey, useT } from "@/lib/i18n";
import { jobStatusClass } from "@/lib/job-view";
import { openSessionSketch } from "@/lib/sketch-actions";
import { AGENT_STATUS_STYLE, sortSubagents } from "@/lib/subagents";
import { cn } from "@/lib/utils";
import { selectFeatures, useConnection } from "@/store/connection";
import { type GroupId, usePanel } from "@/store/panel";
import {
  focusSubagentInMain,
  openNewTerminalTab,
  openWorkflowRunsTab,
} from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";

type StaticEntry = {
  id: string;
  label: MsgKey;
  hint: MsgKey;
  icon: LucideIcon;
  run: () => void;
};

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

function primaryPanelEntries(
  sessionId: string,
  groupId: GroupId,
  browserEnabled: boolean,
): StaticEntry[] {
  const panel = usePanel.getState();
  const ui = useUi.getState().set;
  const fourth: StaticEntry = browserEnabled
    ? {
        id: "browser",
        label: "insp.browser",
        hint: "nt.browser_hint",
        icon: GlobeIcon,
        run: () => panel.openTab(sessionId, { kind: "browser" }, { group: groupId }),
      }
    : {
        id: "quick-open",
        label: "nt.quick_open",
        hint: "nt.quick_open_hint",
        icon: FileSearchIcon,
        run: () => ui({ quickOpen: true }),
      };

  return [
    {
      id: "files",
      label: "insp.files",
      hint: "nt.files_hint",
      icon: FolderIcon,
      run: () => panel.setExplorer(sessionId, "files"),
    },
    {
      id: "changes",
      label: "insp.changes",
      hint: "nt.changes_hint",
      icon: GitCompareArrowsIcon,
      run: () => panel.openTab(sessionId, { kind: "changes" }, { group: groupId }),
    },
    {
      id: "terminal",
      label: "insp.terminal",
      hint: "nt.terminal_hint",
      icon: SquareTerminalIcon,
      run: () => void openNewTerminalTab(sessionId, undefined, { group: groupId }),
    },
    fourth,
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
  ];
}

function secondaryPanelEntries(
  sessionId: string,
  groupId: GroupId,
  browserEnabled: boolean,
): StaticEntry[] {
  const ui = useUi.getState().set;
  const items: StaticEntry[] = [];
  if (browserEnabled) {
    items.push({
      id: "quick-open",
      label: "nt.quick_open",
      hint: "nt.quick_open_hint",
      icon: FileSearchIcon,
      run: () => ui({ quickOpen: true }),
    });
  }
  items.push(
    {
      id: "workflows",
      label: "wfr.runs_title",
      hint: "nt.workflows_hint",
      icon: NetworkIcon,
      run: () => openWorkflowRunsTab(sessionId, groupId),
    },
    {
      id: "sketch",
      label: "ac.draw_sketch",
      hint: "nt.sketch_hint",
      icon: PenToolIcon,
      run: () => openSessionSketch(sessionId),
    },
  );
  return items;
}

export function LauncherTab({
  sessionId,
  groupId = "primary",
  autoFocus = true,
  dismissible = true,
}: {
  sessionId: string;
  groupId?: GroupId;
  /** 仅在主动点 `+` 切入新标签页时聚焦搜索框，避免作为空白首页时抢走主对话框输入焦点。 */
  autoFocus?: boolean;
  /** 空组首页按 Esc 只清空搜索框；有标签或下分屏空组时允许按 Esc 退出 Launcher。 */
  dismissible?: boolean;
}) {
  const t = useT();
  const [query, setQuery] = useState("");
  const isDraft = sessionId === "draft-session";
  const features = useConnection(selectFeatures);
  const browserEnabled = features?.browser !== false;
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

  const primaryEntries = useMemo(
    () => primaryPanelEntries(sessionId, groupId, browserEnabled),
    [sessionId, groupId, browserEnabled],
  );
  const secondaryEntries = useMemo(
    () => secondaryPanelEntries(sessionId, groupId, browserEnabled),
    [sessionId, groupId, browserEnabled],
  );

  const modifiedFiles = useMemo(() => aggregateSessionDiffs(diffs), [diffs]);
  const diffTotals = useMemo(() => {
    let added = 0;
    let removed = 0;
    for (const file of modifiedFiles) {
      const s = diffStats(file);
      added += s.added;
      removed += s.removed;
    }
    return { added, removed };
  }, [modifiedFiles]);

  const agents = useMemo(() => sortSubagents(Object.values(agentsMap ?? {})), [agentsMap]);
  const jobs = useMemo(
    () =>
      Object.values(jobsMap ?? {}).toSorted((left, right) => {
        const leftLive = left.status === "running" ? 1 : 0;
        const rightLive = right.status === "running" ? 1 : 0;
        return rightLive - leftLive || right.started_at_ms - left.started_at_ms;
      }),
    [jobsMap],
  );
  const runningJobsCount = useMemo(
    () => jobs.filter((job) => job.status === "running").length,
    [jobs],
  );

  // 搜索态全量分组列表（保留所有静态入口与动态会话上下文）。
  const filteredSections = useMemo<LauncherSection[]>(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return [];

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
      {
        key: "panels",
        heading: t("nt.panels"),
        items: toStatic([...primaryEntries, ...secondaryEntries]),
      },
    ];

    if (agents.length > 0) {
      all.push({
        key: "subagents",
        heading: t("nt.subagents_n", { n: agents.length }),
        items: agents.map((agent) => {
          const style = AGENT_STATUS_STYLE[agent.status];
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
            run: () => focusSubagentInMain(sessionId, agent.id),
          };
        }),
      });
    }

    if (jobs.length > 0) {
      all.push({
        key: "bg-tasks",
        heading: t("nt.bg_tasks_n", { n: jobs.length }),
        items: jobs.map((job) => {
          const cmd = job.command.split("\n", 1)[0] || job.job_id;
          return {
            key: `job:${job.job_id}`,
            searchText: `${cmd} ${job.job_id} job task`.toLowerCase(),
            icon: <TerminalIcon className={cn("size-3.5 shrink-0", jobStatusClass(job, true))} />,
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

    return all
      .map((section) => ({
        ...section,
        items: section.items.filter((item) => item.searchText.includes(needle)),
      }))
      .filter((section) => section.items.length > 0);
  }, [
    query,
    primaryEntries,
    secondaryEntries,
    agents,
    jobs,
    modifiedFiles,
    cwd,
    sessionId,
    groupId,
    t,
  ]);

  const searching = query.trim().length > 0;
  const hasContext = modifiedFiles.length > 0 || agents.length > 0 || jobs.length > 0;

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-y-auto">
      <div
        className={cn(
          "mx-auto flex w-full max-w-xl flex-col gap-6 px-5 py-8",
          !searching && !hasContext && "my-auto pb-14",
        )}
      >
        {/* 顶部柔灰搜索框：直达全部面板、文件变更、子代理与后台任务。 */}
        <label className="flex h-10 items-center gap-2.5 rounded-xl bg-code px-3.5">
          <SearchIcon className="size-4 shrink-0 text-text-tertiary" />
          <input
            // biome-ignore lint/a11y/noAutofocus: 仅由用户显式点击 `+` 打开 Launcher 时聚焦
            autoFocus={autoFocus}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.nativeEvent.isComposing) return;
              if (event.key === "Escape") {
                event.preventDefault();
                if (query) setQuery("");
                else if (dismissible) usePanel.getState().closeLauncher(sessionId, groupId);
                return;
              }
              if (event.key !== "Enter") return;
              event.preventDefault();
              const first = searching ? filteredSections[0]?.items[0] : primaryEntries[0];
              if (first) setTimeout(first.run, 0);
            }}
            placeholder={t("nt.ph")}
            aria-label={t("nt.ph")}
            className="min-w-0 flex-1 bg-transparent text-ui text-foreground outline-none placeholder:text-text-tertiary"
          />
        </label>

        {searching ? (
          filteredSections.length === 0 ? (
            <p className="py-6 text-center text-ui text-text-tertiary">{t("nt.empty")}</p>
          ) : (
            <div className="flex flex-col gap-5">
              {filteredSections.map((section) => (
                <section key={section.key} className="flex flex-col gap-0.5">
                  <h3 className="px-2 pb-1 text-xs font-medium text-text-tertiary">
                    {section.heading}
                  </h3>
                  {section.items.map((item) => (
                    <button
                      key={item.key}
                      type="button"
                      onClick={item.run}
                      className="group/entry flex h-9 items-center gap-2.5 rounded-lg px-2.5 text-left text-ui text-foreground transition-colors hover:bg-surface-hover focus-visible:bg-surface-hover focus-visible:outline-none"
                    >
                      {item.icon}
                      <span className="min-w-0 truncate">{item.title}</span>
                      {item.subtitle && (
                        <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary group-hover/entry:text-muted-foreground">
                          {item.subtitle}
                        </span>
                      )}
                      {item.trailing && <span className="ml-auto shrink-0">{item.trailing}</span>}
                    </button>
                  ))}
                </section>
              ))}
            </div>
          )
        ) : (
          <>
            {/* 主区：2×3 高频工作台无框柔灰卡片 + 下方紧凑次级动作行。 */}
            <div className="flex flex-col gap-3">
              <div className="grid grid-cols-1 gap-2 min-[380px]:grid-cols-2">
                {primaryEntries.map((item) => {
                  const Icon = item.icon;
                  let badge: ReactNode = null;
                  if (item.id === "changes" && modifiedFiles.length > 0) {
                    badge = <DiffStat {...diffTotals} />;
                  } else if (item.id === "jobs" && runningJobsCount > 0) {
                    badge = (
                      <span className="font-mono text-2xs tabular-nums text-brand">
                        {runningJobsCount}
                      </span>
                    );
                  }

                  return (
                    <button
                      key={item.id}
                      type="button"
                      onClick={item.run}
                      className="group/card flex flex-col gap-1.5 rounded-xl bg-code/70 px-3.5 py-3 text-left transition-colors hover:bg-accent focus-visible:bg-accent focus-visible:outline-none"
                    >
                      <div className="flex items-center gap-2">
                        <Icon className="size-4 shrink-0 text-muted-foreground transition-colors group-hover/card:text-foreground" />
                        <span className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">
                          {t(item.label)}
                        </span>
                        {badge}
                      </div>
                      <p className="truncate text-xs text-text-tertiary">{t(item.hint)}</p>
                    </button>
                  );
                })}
              </div>

              {/* 次级工作台动作：内容左缘对齐卡片 14px 基准线，轻量静谧不抢视线。 */}
              <div className="flex flex-wrap items-center gap-1 px-1">
                {secondaryEntries.map((item) => {
                  const Icon = item.icon;
                  return (
                    <button
                      key={item.id}
                      type="button"
                      title={t(item.hint)}
                      onClick={item.run}
                      className="inline-flex h-8 items-center gap-1.5 rounded-lg px-2.5 text-xs text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground focus-visible:bg-surface-hover focus-visible:outline-none"
                    >
                      <Icon className="size-3.5 shrink-0" />
                      <span>{t(item.label)}</span>
                    </button>
                  );
                })}
              </div>
            </div>

            {/* 当前会话动态上下文：按需出现，无内容时完全留白。 */}
            {hasContext && (
              <div className="flex flex-col gap-5 border-t border-border-subtle pt-5">
                {modifiedFiles.length > 0 && (
                  <section className="flex flex-col gap-0.5">
                    <div className="flex items-center justify-between px-2 pb-1">
                      <h3 className="text-xs font-medium text-text-tertiary">
                        {t("nt.modified_files_n", { n: modifiedFiles.length })}
                      </h3>
                      {modifiedFiles.length > 5 && (
                        <button
                          type="button"
                          onClick={() =>
                            usePanel
                              .getState()
                              .openTab(sessionId, { kind: "changes" }, { group: groupId })
                          }
                          className="text-xs text-muted-foreground transition-colors hover:text-foreground"
                        >
                          {t("panel.changes_overview")}
                        </button>
                      )}
                    </div>
                    {modifiedFiles.slice(0, 5).map((file) => {
                      const rel = relativeToCwd(file.path, cwd);
                      const slash = Math.max(rel.lastIndexOf("/"), rel.lastIndexOf("\\"));
                      const dir = slash >= 0 ? rel.slice(0, slash) : "";
                      const name = slash >= 0 ? rel.slice(slash + 1) : rel;
                      const stats = diffStats(file);
                      return (
                        <button
                          key={file.path}
                          type="button"
                          onClick={() =>
                            usePanel
                              .getState()
                              .openTab(
                                sessionId,
                                { kind: "diff", path: file.path },
                                { group: groupId, preview: false },
                              )
                          }
                          className="flex h-8 items-center gap-2 rounded-lg px-2 text-left text-ui text-foreground transition-colors hover:bg-surface-hover"
                        >
                          <FileTypeIcon name={name} className="size-3.5 shrink-0" />
                          <span className="shrink-0 truncate">{name}</span>
                          {dir && (
                            <span className="min-w-0 flex-1 truncate text-xs text-text-tertiary">
                              {dir}
                            </span>
                          )}
                          <DiffStat {...stats} className="ml-auto shrink-0" />
                        </button>
                      );
                    })}
                  </section>
                )}

                {agents.length > 0 && (
                  <section className="flex flex-col gap-0.5">
                    <h3 className="px-2 pb-1 text-xs font-medium text-text-tertiary">
                      {t("nt.subagents_n", { n: agents.length })}
                    </h3>
                    {agents.slice(0, 5).map((agent) => {
                      const style = AGENT_STATUS_STYLE[agent.status];
                      const title = agent.title || agent.id;
                      return (
                        <button
                          key={agent.id}
                          type="button"
                          onClick={() => focusSubagentInMain(sessionId, agent.id)}
                          className="flex h-8 items-center gap-2 rounded-lg px-2 text-left text-ui text-foreground transition-colors hover:bg-surface-hover"
                        >
                          <span className={cn("size-1.5 shrink-0 rounded-full", style.dot)} />
                          <span className="min-w-0 flex-1 truncate">{title}</span>
                          <span className="shrink-0 text-2xs text-text-tertiary">
                            {t(style.label)}
                          </span>
                        </button>
                      );
                    })}
                  </section>
                )}

                {jobs.length > 0 && (
                  <section className="flex flex-col gap-0.5">
                    <h3 className="px-2 pb-1 text-xs font-medium text-text-tertiary">
                      {t("nt.bg_tasks_n", { n: jobs.length })}
                    </h3>
                    {jobs.slice(0, 4).map((job) => {
                      const cmd = job.command.split("\n", 1)[0] || job.job_id;
                      return (
                        <button
                          key={job.job_id}
                          type="button"
                          onClick={() =>
                            usePanel
                              .getState()
                              .openTab(
                                sessionId,
                                { kind: "jobs" },
                                { group: groupId, preview: false },
                              )
                          }
                          className="flex h-8 items-center gap-2 rounded-lg px-2 text-left text-ui text-foreground transition-colors hover:bg-surface-hover"
                        >
                          <TerminalIcon
                            className={cn("size-3.5 shrink-0", jobStatusClass(job, true))}
                          />
                          <span className="min-w-0 flex-1 truncate font-mono text-xs">{cmd}</span>
                          <span className="shrink-0 font-mono text-2xs text-text-tertiary">
                            {job.job_id}
                          </span>
                        </button>
                      );
                    })}
                  </section>
                )}
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}
