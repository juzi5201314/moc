// 检查面板的「新标签页（Launcher）」：不在标签条中占位，打开实际标签或切换回已有标签后自动退出。
// 居中搜索框 + Panels（打开面板标签）/ Tools（打开独立弹窗）。

import {
  ActivityIcon,
  FileSearchIcon,
  FlagIcon,
  FolderIcon,
  GitCompareArrowsIcon,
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
  WrenchIcon,
} from "lucide-react";
import { useMemo, useState } from "react";
import { type MsgKey, useT } from "@/lib/i18n";
import { openSessionSketch } from "@/lib/sketch-actions";
import { type GroupId, usePanel } from "@/store/panel";
import { openNewTerminalTab, openWorkflowRunsTab } from "@/store/panel-actions";
import { openSettings, useUi } from "@/store/ui";

type Entry = { id: string; label: MsgKey; hint: MsgKey; icon: LucideIcon; run: () => void };

function entries(sessionId: string, groupId: GroupId): { group: MsgKey; items: Entry[] }[] {
  const panel = usePanel.getState();
  const ui = useUi.getState().set;
  return [
    {
      group: "nt.panels",
      items: [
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
      ],
    },
    {
      group: "nt.tools",
      items: [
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
      ],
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
  const groups = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return entries(sessionId, groupId)
      .map(({ group, items }) => ({
        group,
        items: needle
          ? items.filter((item) =>
              `${t(item.label)} ${t(item.hint)} ${item.id}`.toLowerCase().includes(needle),
            )
          : items,
      }))
      .filter(({ items }) => items.length > 0);
  }, [query, sessionId, groupId, t]);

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
              const first = groups[0]?.items[0];
              // 等本次按键结束再开弹窗或新标签，避免 Enter 落到刚获焦的按钮上。
              if (first) setTimeout(first.run, 0);
            }}
            placeholder={t("nt.ph")}
            aria-label={t("nt.ph")}
            className="min-w-0 flex-1 bg-transparent text-ui text-foreground outline-none placeholder:text-text-tertiary"
          />
        </label>
        {groups.length === 0 ? (
          <p className="text-center text-ui text-text-tertiary">{t("nt.empty")}</p>
        ) : (
          groups.map(({ group, items }) => (
            <section key={group} className="flex flex-col">
              <h3 className="px-2 pb-1.5 text-xs font-medium text-text-tertiary">{t(group)}</h3>
              {items.map((item) => {
                const Icon = item.icon;
                return (
                  <button
                    key={item.id}
                    type="button"
                    onClick={item.run}
                    className="group/entry flex h-8 items-center gap-2.5 rounded-md px-2 text-left text-ui text-foreground transition-colors hover:bg-surface-hover focus-visible:bg-surface-hover focus-visible:outline-none"
                  >
                    <Icon className="size-4 shrink-0 text-muted-foreground" />
                    <span className="shrink-0">{t(item.label)}</span>
                    <span className="min-w-0 truncate text-xs text-text-tertiary group-hover/entry:text-muted-foreground group-focus-visible/entry:text-muted-foreground">
                      {t(item.hint)}
                    </span>
                  </button>
                );
              })}
            </section>
          ))
        )}
      </div>
    </div>
  );
}
