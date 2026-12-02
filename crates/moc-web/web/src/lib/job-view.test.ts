import { describe, expect, it } from "vitest";
import {
  jobFailed,
  jobNeedsAttention,
  jobNonZeroExit,
  jobRunState,
  jobSignalTerminated,
  jobStatusClass,
  jobStatusLabel,
  jobUnexpectedPersistentExit,
} from "@/lib/job-view";
import type { JobInfo } from "@/protocol/types";

function makeJob(patch: Partial<JobInfo> = {}): JobInfo {
  return {
    job_id: "job_1",
    tool_call_id: "bash_1",
    command: "cargo test",
    status: "running",
    lifecycle: "monitored",
    origin: "explicit",
    stalled: false,
    output_elided: false,
    started_at_ms: 1_000,
    log_uri: "artifact://jobs/job_1.log",
    ...patch,
  };
}

describe("job-view 统一展示语义", () => {
  it("区分明确故障、温和警示与中性停止", () => {
    const running = makeJob({ status: "running" });
    expect(jobFailed(running)).toBe(false);
    expect(jobNeedsAttention(running)).toBe(false);
    expect(jobRunState(running)).toBe("running");
    expect(jobStatusClass(running)).toBe("text-text-tertiary");
    expect(jobStatusClass(running, true)).toBe("text-brand");
    expect(jobStatusLabel(running)).toBe("running");

    const stalled = makeJob({ status: "running", stalled: true });
    expect(jobFailed(stalled)).toBe(false);
    expect(jobNeedsAttention(stalled)).toBe(true);
    expect(jobStatusClass(stalled)).toBe("text-warn");
    expect(jobStatusClass(stalled, true)).toBe("text-warn");
    expect(jobStatusLabel(stalled)).toBe("stalled");

    const killing = makeJob({ status: "killing" });
    expect(jobRunState(killing)).toBe("running");
    expect(jobStatusClass(killing, true)).toBe("text-text-tertiary");
    expect(jobStatusLabel(killing)).toBe("stopping");

    const killed = makeJob({ status: "killed" });
    expect(jobFailed(killed)).toBe(false);
    expect(jobNeedsAttention(killed)).toBe(false);
    expect(jobRunState(killed)).toBe("cancelled");
    expect(jobStatusClass(killed)).toBe("text-text-tertiary");
    expect(jobStatusClass(killed, true)).toBe("text-text-tertiary");
    expect(jobStatusLabel(killed)).toBe("stopped");

    const timedOut = makeJob({ status: "timed_out" });
    expect(jobFailed(timedOut)).toBe(true);
    expect(jobNeedsAttention(timedOut)).toBe(true);
    expect(jobRunState(timedOut)).toBe("error");
    expect(jobStatusClass(timedOut)).toBe("text-destructive");
    expect(jobStatusLabel(timedOut)).toBe("timed out");
  });

  it("monitored 非零退出仅温和警示且不进异常汇总，信号终止需关注并优先显示信号名", () => {
    const ok = makeJob({ status: "exited", exit_code: 0 });
    expect(jobFailed(ok)).toBe(false);
    expect(jobNonZeroExit(ok)).toBe(false);
    expect(jobNeedsAttention(ok)).toBe(false);
    expect(jobStatusClass(ok)).toBe("text-text-tertiary");
    expect(jobStatusClass(ok, true)).toBe("text-success");
    expect(jobStatusLabel(ok)).toBe("finished");

    const nonZero = makeJob({ status: "exited", exit_code: 2 });
    expect(jobNonZeroExit(nonZero)).toBe(true);
    expect(jobFailed(nonZero)).toBe(false);
    expect(jobNeedsAttention(nonZero)).toBe(false);
    expect(jobRunState(nonZero)).toBe("completed");
    expect(jobStatusClass(nonZero)).toBe("text-warn");
    expect(jobStatusClass(nonZero, true)).toBe("text-warn");
    expect(jobStatusLabel(nonZero)).toBe("exit 2");

    const signaled = makeJob({ status: "exited", exit_code: null, signal: "SIGTERM" });
    expect(jobSignalTerminated(signaled)).toBe(true);
    expect(jobFailed(signaled)).toBe(false);
    expect(jobNeedsAttention(signaled)).toBe(true);
    expect(jobRunState(signaled)).toBe("completed");
    expect(jobStatusClass(signaled)).toBe("text-warn");
    expect(jobStatusLabel(signaled)).toBe("SIGTERM");

    const noCode = makeJob({ status: "exited", exit_code: null, signal: null });
    expect(jobSignalTerminated(noCode)).toBe(true);
    expect(jobNeedsAttention(noCode)).toBe(true);
    expect(jobStatusLabel(noCode)).toBe("no exit code");
  });

  it("persistent 常驻服务自行退出（含 exit 0）一律标为明确失败，主动停止保持中性", () => {
    const exitZero = makeJob({ lifecycle: "persistent", status: "exited", exit_code: 0 });
    expect(jobUnexpectedPersistentExit(exitZero)).toBe(true);
    expect(jobFailed(exitZero)).toBe(true);
    expect(jobNeedsAttention(exitZero)).toBe(true);
    expect(jobRunState(exitZero)).toBe("error");
    expect(jobStatusClass(exitZero)).toBe("text-destructive");
    expect(jobStatusClass(exitZero, true)).toBe("text-destructive");
    expect(jobStatusLabel(exitZero)).toBe("exited unexpectedly · exit 0");

    const exitCode = makeJob({ lifecycle: "persistent", status: "exited", exit_code: 137 });
    expect(jobStatusLabel(exitCode)).toBe("exited unexpectedly · exit 137");

    const exitSig = makeJob({
      lifecycle: "persistent",
      status: "exited",
      exit_code: null,
      signal: "SIGKILL",
    });
    expect(jobStatusLabel(exitSig)).toBe("exited unexpectedly · SIGKILL");

    const exitBare = makeJob({ lifecycle: "persistent", status: "exited", exit_code: null });
    expect(jobStatusLabel(exitBare)).toBe("exited unexpectedly");

    const stopped = makeJob({ lifecycle: "persistent", status: "killed" });
    expect(jobUnexpectedPersistentExit(stopped)).toBe(false);
    expect(jobFailed(stopped)).toBe(false);
    expect(jobNeedsAttention(stopped)).toBe(false);
    expect(jobRunState(stopped)).toBe("cancelled");
    expect(jobStatusClass(stopped, true)).toBe("text-text-tertiary");
    expect(jobStatusLabel(stopped)).toBe("stopped");
  });
});
