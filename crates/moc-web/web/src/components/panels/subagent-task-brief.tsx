// Full View 顶部吸顶的可折叠 Task Brief 摘要条：
// 展示父代理下发给子代理的初始任务、模型、耗时与本子代理改动行数，避免长对话滚落后丢失任务上下文。

import { ChevronRightIcon } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { MessageResponse } from "@/components/ai-elements/message";
import { DiffStat, diffStats } from "@/components/panels/diff-file";
import { formatDuration } from "@/lib/format";
import { useT } from "@/lib/i18n";
import { modelName } from "@/lib/models";
import { extractInitialParentTask, isSubagentActive, subagentDurationMs } from "@/lib/subagents";
import { cn } from "@/lib/utils";
import { useTranscript } from "@/store/transcript";

export function SubagentTaskBrief({
  parentSessionId,
  agentId,
}: {
  parentSessionId: string;
  agentId: string;
}) {
  const t = useT();
  const agentInfo = useTranscript((state) => state.bySession[parentSessionId]?.agents[agentId]);
  const view = useTranscript((state) => state.bySession[agentId]);
  const [open, setOpen] = useState(false);

  const task = useMemo(() => extractInitialParentTask(view?.blocks ?? []), [view?.blocks]);
  const active = isSubagentActive(agentInfo?.status, view?.running);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [active]);

  const diffTotal = useMemo(() => {
    let added = 0;
    let removed = 0;
    for (const record of view?.diffs ?? []) {
      for (const file of record.diff.files) {
        const stat = diffStats(file);
        added += stat.added;
        removed += stat.removed;
      }
    }
    return { added, removed };
  }, [view?.diffs]);

  if (!task) return null;

  const firstLine = task.split("\n", 1)[0]?.trim() ?? task;
  const model = agentInfo?.model || view?.info.model;
  const durationMs = agentInfo ? subagentDurationMs(agentInfo, now) : null;

  return (
    <div className="shrink-0 pb-2">
      <div className="moc-chat-column rounded-xl bg-code ring-1 ring-inset ring-border-subtle">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((value) => !value)}
          className="flex w-full min-w-0 items-center gap-2 px-3.5 py-2 text-left text-xs transition-colors hover:text-foreground"
        >
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 text-text-tertiary motion-safe:transition-transform",
              open && "rotate-90",
            )}
          />
          <span className="shrink-0 font-medium text-foreground">{t("ag.task_brief")}</span>
          {!open && (
            <span className="min-w-0 flex-1 truncate text-muted-foreground">{firstLine}</span>
          )}
          {open && <span className="flex-1" />}
          <span className="flex shrink-0 items-center gap-2 font-mono text-2xs tabular-nums text-text-tertiary">
            {model && <span className="hidden sm:inline">{modelName(model)}</span>}
            {durationMs !== null && <span>{formatDuration(durationMs)}</span>}
            {(diffTotal.added > 0 || diffTotal.removed > 0) && (
              <DiffStat added={diffTotal.added} removed={diffTotal.removed} className="text-2xs" />
            )}
          </span>
        </button>
        {open && (
          <div className="max-h-56 overflow-y-auto border-t border-border-subtle px-3.5 py-2.5 text-ui [--moc-prose-bg:var(--code-bg)] [--moc-prose-size:var(--font-size-ui)]">
            <MessageResponse mode="static">{task}</MessageResponse>
          </div>
        )}
      </div>
    </div>
  );
}
