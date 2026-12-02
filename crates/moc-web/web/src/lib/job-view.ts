// 任务状态的展示语义：区分明确故障、温和警示与中性停止，确保前后台与面板口径一致。
import { t } from "@/lib/i18n";
import type { JobInfo } from "@/protocol/types";

export function jobActive(job: JobInfo): boolean {
  return job.status === "running" || job.status === "killing";
}

/** 常驻服务未经主动停止而自行退出（即便 exit 0 也视为异常退出）。 */
export function jobUnexpectedPersistentExit(job: JobInfo): boolean {
  return job.lifecycle === "persistent" && job.status === "exited";
}

/** 仅明确故障视为失败：超时或常驻服务意外退出。 */
export function jobFailed(job: JobInfo): boolean {
  return job.status === "timed_out" || jobUnexpectedPersistentExit(job);
}

/** monitored 任务未经主动停止被信号终止（或历史无退出码记录）。 */
export function jobSignalTerminated(job: JobInfo): boolean {
  return job.status === "exited" && job.lifecycle !== "persistent" && job.exit_code == null;
}

/** monitored 任务正常收尾但返回非零退出码（事实警示，不视为工具故障）。 */
export function jobNonZeroExit(job: JobInfo): boolean {
  return (
    job.status === "exited" &&
    job.lifecycle !== "persistent" &&
    job.exit_code != null &&
    job.exit_code !== 0
  );
}

/** 是否进入对话流异常汇总：排除普通非零退出与主动停止。 */
export function jobNeedsAttention(job: JobInfo): boolean {
  return jobFailed(job) || jobSignalTerminated(job) || (job.status === "running" && job.stalled);
}

export function jobRunState(job: JobInfo): "running" | "cancelled" | "error" | "completed" {
  if (jobActive(job)) return "running";
  if (job.status === "killed") return "cancelled";
  return jobFailed(job) ? "error" : "completed";
}

export function jobStatusClass(job: JobInfo, panel = false): string {
  if (jobFailed(job)) return "text-destructive";
  if (
    jobNonZeroExit(job) ||
    jobSignalTerminated(job) ||
    (job.status === "running" && job.stalled)
  ) {
    return "text-warn";
  }
  if (panel) {
    if (job.status === "running") return "text-brand";
    if (job.status === "exited" && job.exit_code === 0) return "text-success";
  }
  return "text-text-tertiary";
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
    case "exited": {
      const signal = job.signal?.trim();
      if (jobUnexpectedPersistentExit(job)) {
        const base = t("act.job_exited_unexpectedly");
        if (job.exit_code != null) return `${base} · ${t("act.job_exit", { code: job.exit_code })}`;
        if (signal) return `${base} · ${signal}`;
        return base;
      }
      if (job.exit_code === 0) return t("act.job_finished");
      if (job.exit_code != null) return t("act.job_exit", { code: job.exit_code });
      if (signal) return signal;
      return t("act.job_no_exit_code");
    }
  }
}
