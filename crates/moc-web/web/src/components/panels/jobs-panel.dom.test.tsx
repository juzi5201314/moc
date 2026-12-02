import { cleanup, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { createView } from "@/lib/transcript-model";
import type { JobInfo, SessionInfo } from "@/protocol/types";
import { useTranscript } from "@/store/transcript";

const rpcCall = vi.fn().mockResolvedValue({ jobs: [] });
vi.mock("@/protocol/client", () => ({
  rpc: { on: vi.fn(), onRequest: vi.fn(), call: (...args: unknown[]) => rpcCall(...args) },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

import { JobsPanel } from "./jobs-panel";

const SESSION: SessionInfo = {
  id: "jobs-session",
  title: "Jobs",
  model: "test/model",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/tmp",
  created_at_ms: 0,
  updated_at_ms: 0,
};

afterEach(() => {
  cleanup();
  rpcCall.mockReset().mockResolvedValue({ jobs: [] });
  useTranscript.setState({ bySession: {} });
});

it("打开尚无任务快照的会话时，后台任务面板能呈现空态", async () => {
  const view = render(
    <TooltipProvider>
      <JobsPanel sessionId="unloaded" />
    </TooltipProvider>,
  );
  await waitFor(() => expect(view.getByText(t("job.empty"))).toBeTruthy());
});

it("任务列表按统一语义渲染退出码、信号、主动停止与常驻服务意外退出", async () => {
  const base: Omit<JobInfo, "job_id" | "tool_call_id" | "command" | "status"> = {
    lifecycle: "monitored",
    origin: "explicit",
    stalled: false,
    output_elided: false,
    started_at_ms: 1_000,
    duration_ms: 500,
    log_uri: "artifact://jobs/j.log",
  };
  const jobs: JobInfo[] = [
    {
      ...base,
      job_id: "job_1",
      tool_call_id: "c1",
      command: "rg x",
      status: "exited",
      exit_code: 2,
    },
    {
      ...base,
      job_id: "job_2",
      tool_call_id: "c2",
      command: "sleep 10",
      status: "exited",
      exit_code: null,
      signal: "SIGTERM",
    },
    { ...base, job_id: "job_3", tool_call_id: "c3", command: "pnpm dev", status: "killed" },
    {
      ...base,
      job_id: "job_4",
      tool_call_id: "c4",
      command: "vite",
      lifecycle: "persistent",
      status: "exited",
      exit_code: 0,
    },
    { ...base, job_id: "job_5", tool_call_id: "c5", command: "cargo test", status: "timed_out" },
  ];
  const sessionView = createView(SESSION);
  sessionView.jobs = Object.fromEntries(jobs.map((job) => [job.job_id, job]));
  useTranscript.setState({ bySession: { [SESSION.id]: sessionView } });
  rpcCall.mockResolvedValue({ jobs });

  const view = render(
    <TooltipProvider>
      <JobsPanel sessionId={SESSION.id} />
    </TooltipProvider>,
  );

  await waitFor(() => expect(view.getByText("exit 2")).toBeTruthy());
  expect(view.getByText("exit 2").className).toContain("text-warn");
  expect(view.getByText("SIGTERM").className).toContain("text-warn");
  expect(view.getByText("stopped").className).toContain("text-text-tertiary");
  expect(view.getByText("exited unexpectedly · exit 0").className).toContain("text-destructive");
  expect(view.getByText("timed out").className).toContain("text-destructive");
});
