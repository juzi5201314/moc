// 任务状态的展示语义：主动停止不是失败，缺少退出码不能替代进程状态。
import { t } from "@/lib/i18n";
import type { JobInfo } from "@/protocol/types";

export function jobActive(job: JobInfo): boolean {
  return job.status === "running" || job.status === "killing";
}

export function jobFailed(job: JobInfo): boolean {
  return (
    job.status === "timed_out" ||
    (job.status === "exited" && job.exit_code != null && job.exit_code !== 0)
  );
}

export function jobRunState(job: JobInfo): "running" | "cancelled" | "error" | "completed" {
  if (jobActive(job)) return "running";
  if (job.status === "killed") return "cancelled";
  return jobFailed(job) ? "error" : "completed";
}

export function jobStatusClass(job: JobInfo, panel = false): string {
  if (jobFailed(job)) return "text-destructive";
  if (jobNeedsAttention(job)) return "text-warn";
  if (panel) {
    if (job.status === "running") return "text-brand";
    if (job.status === "exited" && job.exit_code === 0) return "text-success";
  }
  return "text-text-tertiary";
}

export function jobNeedsAttention(job: JobInfo): boolean {
  return (
    jobFailed(job) ||
    (job.status === "running" && job.stalled) ||
    (job.status === "exited" && job.exit_code == null)
  );
}

export function jobLabel(job: JobInfo): string {
  return job.description?.trim() || t("act.background_task");
}

export function jobStatusLabel(job: JobInfo): string {
  switch (job.status) {
    case "running":
      return t(job.stalled ? "act.job_stalled" : "act.job_running");
    case "killing":
      return t("act.job_stopping");
    case "killed":
      return t("act.job_killed");
    case "timed_out":
      return t("act.job_timed_out");
    case "exited":
      if (job.exit_code === 0) return t("act.job_finished");
      if (job.exit_code == null) return t("act.job_no_exit_code");
      return t("act.job_exit", { code: job.exit_code });
  }
}
