// 后台与前台任务面板（从原 JobsDialog 迁入右侧检查面板标签）。
// 展示实时刷新的任务列表、终止操作，以及底部自适应日志尾部预览（可一键在面板打开完整 ANSI 日志）。

import {
  ClipboardIcon,
  ExternalLinkIcon,
  Loader2Icon,
  OctagonXIcon,
  RefreshCwIcon,
  TerminalIcon,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Button } from "@/components/ui/button";
import { formatDuration } from "@/lib/format";
import { t, useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { JobInfo, JobOutputResult, JobResult } from "@/protocol/types";
import { openFile } from "@/store/files";
import { refreshJobs, useTranscript } from "@/store/transcript";

function statusLabel(job: JobInfo): string {
  if (job.status === "running") return job.stalled ? t("job.stalled") : t("ag.running");
  if (job.status === "killing") return t("job.killing");
  if (job.status === "timed_out") return t("job.timed_out");
  if (job.status === "killed") return t("job.killed");
  return job.exit_code === 0 ? t("ag.completed") : t("job.exited", { code: job.exit_code ?? "?" });
}

function statusClass(job: JobInfo): string {
  if (job.status === "running") return job.stalled ? "text-warn" : "text-brand";
  if (job.status === "exited" && job.exit_code === 0) return "text-success";
  return "text-destructive";
}

function elapsed(job: JobInfo, now: number): string {
  return formatDuration(job.duration_ms ?? Math.max(0, now - job.started_at_ms));
}

export function JobsPanel({ sessionId }: { sessionId: string }) {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const jobMap = useTranscript((state) => state.bySession[sessionId]?.jobs);
  const jobs = useMemo(() => Object.values(jobMap ?? {}), [jobMap]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [output, setOutput] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [now, setNow] = useState(() => Date.now());

  const selected = useMemo(
    () => (selectedId ? (jobs.find((item) => item.job_id === selectedId) ?? null) : null),
    [jobs, selectedId],
  );

  const reload = () => {
    if (isDraft) return;
    setLoading(true);
    void refreshJobs(sessionId)
      .catch((error) =>
        toast.error(
          t("job.load_failed", { error: error instanceof Error ? error.message : String(error) }),
        ),
      )
      .finally(() => setLoading(false));
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: 切换会话时重新拉取任务列表并每秒更新运行耗时
  useEffect(() => {
    if (isDraft) return;
    reload();
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [isDraft, sessionId]);

  const loadOutput = (job: JobInfo) => {
    setSelectedId(job.job_id);
    setOutput(null);
    void rpc
      .call<JobOutputResult>("job/output", {
        session_id: sessionId,
        job_id: job.job_id,
        tail_lines: 200,
      })
      .then((result) => setOutput(result.text))
      .catch((error) =>
        toast.error(
          t("job.log_failed", { error: error instanceof Error ? error.message : String(error) }),
        ),
      );
  };

  const kill = (job: JobInfo) => {
    void rpc
      .call<JobResult>("job/kill", { session_id: sessionId, job_id: job.job_id })
      .then(() => toast.success(t("job.killed_id", { id: job.job_id })))
      .catch((error) =>
        toast.error(
          t("job.kill_failed", { error: error instanceof Error ? error.message : String(error) }),
        ),
      );
  };

  const openFullLog = (job: JobInfo) => {
    if (job.log_uri.includes("://")) {
      openFile(sessionId, { kind: "resource", uri: job.log_uri }, { pin: true });
    } else {
      window.open(job.log_uri, "_blank", "noopener,noreferrer");
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-8 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-3">
        <span className="truncate text-xs text-muted-foreground">{t("job.desc")}</span>
        {!isDraft && (
          <IconButton label={t("it.refresh")} size="xs" onClick={reload} disabled={loading}>
            {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          </IconButton>
        )}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto p-2">
        {jobs.length === 0 ? (
          <PanelEmpty title={t("job.empty")} />
        ) : (
          <div className="flex flex-col gap-1">
            {jobs.map((job) => (
              <div
                key={job.job_id}
                className={cn(
                  "flex items-center rounded-lg transition-colors",
                  selected?.job_id === job.job_id ? "bg-accent" : "hover:bg-surface-hover",
                )}
              >
                <button
                  type="button"
                  onClick={() => loadOutput(job)}
                  className="flex min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2.5 py-2 text-left"
                >
                  <TerminalIcon className={cn("size-4 shrink-0", statusClass(job))} />
                  <span className="min-w-0 flex-1">
                    <span className="flex items-center gap-2 text-ui">
                      <span className="font-mono text-xs text-text-tertiary">{job.job_id}</span>
                      <span className={cn("text-xs", statusClass(job))}>{statusLabel(job)}</span>
                      <span className="text-xs tabular-nums text-text-tertiary">
                        {elapsed(job, now)}
                      </span>
                    </span>
                    <span className="mt-0.5 block truncate font-mono text-xs text-muted-foreground">
                      $ {job.command}
                    </span>
                  </span>
                </button>
                {job.status === "running" && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-xs"
                    className="mr-1.5"
                    title={t("job.kill")}
                    onClick={() => kill(job)}
                  >
                    <OctagonXIcon className="size-3.5 text-destructive" />
                  </Button>
                )}
              </div>
            ))}
          </div>
        )}
      </div>

      {selected && (
        <div className="flex max-h-[48%] min-h-36 shrink-0 flex-col border-t border-border-subtle">
          <div className="flex h-8 shrink-0 items-center justify-between gap-2 px-3 text-xs text-muted-foreground">
            <span className="truncate font-mono">
              {selected.job_id} · {t("job.log_tail")}
            </span>
            <div className="flex shrink-0 items-center gap-0.5">
              <IconButton
                label={t("job.copy_log")}
                size="xs"
                disabled={output === null}
                onClick={() => {
                  if (output !== null) {
                    void navigator.clipboard.writeText(output);
                    toast.success(t("job.log_copied"));
                  }
                }}
              >
                <ClipboardIcon />
              </IconButton>
              <IconButton label={t("job.open_log")} size="xs" onClick={() => openFullLog(selected)}>
                <ExternalLinkIcon />
              </IconButton>
            </div>
          </div>
          <pre className="min-h-0 flex-1 overflow-auto bg-code px-3 py-2 font-mono text-xs whitespace-pre-wrap text-muted-foreground">
            {output ?? <Loader2Icon className="size-3.5 animate-spin" />}
          </pre>
        </div>
      )}
    </div>
  );
}
