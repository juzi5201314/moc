import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { invalidateGitBranch, resetGitBranchCache } from "@/lib/use-git-branch";
import { rpc } from "@/protocol/client";
import type {
  SessionInfo,
  WorkspaceGitBranchesResult,
  WorkspaceGitBranchResult,
  WorkspaceGitSwitchParams,
  WorkspaceGitSwitchResult,
  WorkspaceWorktreeOpenParams,
} from "@/protocol/types";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { GitBranchPicker } from "./git-branch-picker";

const initialLocale = useI18n.getState().locale;
const scrollIntoView = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");
let callSpy: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", {
    configurable: true,
    value: vi.fn(),
  });
  useI18n.setState({ locale: "zh" });
  resetGitBranchCache();
  callSpy = vi.spyOn(rpc, "call");
});

afterEach(() => {
  cleanup();
  resetGitBranchCache();
  useI18n.setState({ locale: initialLocale });
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  if (scrollIntoView)
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", scrollIntoView);
  else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
});

it("支持输入新分支名直接创建并切换，且即时更新按钮标签", async () => {
  let currentBranch = "master";
  callSpy.mockImplementation(async (method: string, params?: unknown) => {
    if (method === "workspace/git_branch") {
      return {
        branch: currentBranch,
        root: "/repo",
        head_oid: "abc1234",
        detached: false,
        unborn: false,
      } satisfies WorkspaceGitBranchResult;
    }
    if (method === "workspace/git_branches") {
      return {
        in_repo: true,
        root: "/repo",
        current: currentBranch,
        head_oid: "abc1234",
        detached: false,
        unborn: false,
        status: { staged: 0, unstaged: 1, untracked: 0, conflicted: 0 },
        local: [{ name: "master", current: true }],
        remote: [{ name: "origin/main", remote: "origin", branch: "main", has_local: false }],
      } satisfies WorkspaceGitBranchesResult;
    }
    if (method === "workspace/git_switch") {
      const p = params as unknown as WorkspaceGitSwitchParams;
      expect(p.create).toBe(true);
      expect(p.branch).toBe("feat/new-branch");
      currentBranch = p.branch;
      return {
        outcome: "switched",
        branch: p.branch,
        previous_branch: "master",
        created: true,
      } satisfies WorkspaceGitSwitchResult;
    }
    throw new Error(`unexpected method: ${method}`);
  });

  const view = render(<GitBranchPicker cwd="/repo" variant="welcome" />);
  const trigger = await view.findByRole("button", { name: /master/ });
  fireEvent.click(trigger);

  const input = await view.findByRole("combobox");
  fireEvent.change(input, { target: { value: "feat/new-branch" } });

  const createOption = await view.findByRole("option", { name: /feat\/new-branch/ });
  fireEvent.click(createOption);

  await waitFor(() => {
    expect(view.getByRole("button", { name: /feat\/new-branch/ })).toBeTruthy();
  });
});

it("脏工作区切换弹确认框，Carry 冲突后收敛为 Stash & switch 并完成切换", async () => {
  let currentBranch = "master";
  const switchCalls: WorkspaceGitSwitchParams[] = [];

  callSpy.mockImplementation(async (method: string, params?: unknown) => {
    if (method === "workspace/git_branch") {
      return {
        branch: currentBranch,
        root: "/repo-dirty",
        head_oid: "1112223",
        detached: false,
        unborn: false,
      } satisfies WorkspaceGitBranchResult;
    }
    if (method === "workspace/git_branches") {
      return {
        in_repo: true,
        root: "/repo-dirty",
        current: currentBranch,
        head_oid: "1112223",
        detached: false,
        unborn: false,
        status: { staged: 0, unstaged: 1, untracked: 1, conflicted: 0 },
        local: [
          { name: "master", current: true },
          { name: "feat/target", current: false },
        ],
        remote: [],
      } satisfies WorkspaceGitBranchesResult;
    }
    if (method === "workspace/git_switch") {
      const p = params as unknown as WorkspaceGitSwitchParams;
      switchCalls.push(p);
      if (p.dirty === "check") {
        return {
          outcome: "needs_confirmation",
          status: { staged: 0, unstaged: 1, untracked: 1, conflicted: 0 },
          dirty_files: ["src/app.ts", "tmp.txt"],
          detached: false,
          overwrite_conflict: false,
        } satisfies WorkspaceGitSwitchResult;
      }
      if (p.dirty === "carry") {
        return {
          outcome: "needs_confirmation",
          status: { staged: 0, unstaged: 1, untracked: 1, conflicted: 0 },
          dirty_files: ["src/app.ts", "tmp.txt"],
          detached: false,
          overwrite_conflict: true,
          conflict_files: ["src/app.ts"],
        } satisfies WorkspaceGitSwitchResult;
      }
      currentBranch = p.branch;
      return {
        outcome: "switched",
        branch: p.branch,
        previous_branch: "master",
        stash_message: "moc: auto-stash from master before switching to feat/target",
        created: false,
      } satisfies WorkspaceGitSwitchResult;
    }
    throw new Error(`unexpected method: ${method}`);
  });

  const view = render(<GitBranchPicker cwd="/repo-dirty" variant="header" />);
  fireEvent.click(await view.findByRole("button", { name: /master/ }));
  fireEvent.click(await view.findByRole("option", { name: "feat/target" }));

  const carryBtn = await view.findByRole("button", { name: "Carry changes" });
  fireEvent.click(carryBtn);

  await waitFor(() => {
    expect(view.queryByRole("button", { name: "Carry changes" })).toBeNull();
    expect(view.getByText("src/app.ts")).toBeTruthy();
  });

  fireEvent.click(view.getByRole("button", { name: "Stash & switch" }));

  await waitFor(() => {
    expect(view.getByRole("button", { name: /feat\/target/ })).toBeTruthy();
  });
  expect(switchCalls.map((call) => call.dirty)).toEqual(["check", "carry", "stash"]);
});

it("外部或 Agent 切分支触发失效时，禁用态顶栏也能即时反映新分支", async () => {
  let currentBranch = "master";
  callSpy.mockImplementation(async (method: string) => {
    if (method === "workspace/git_branch") {
      return {
        branch: currentBranch,
        root: "/repo-live",
        head_oid: "999aaaa",
        detached: false,
        unborn: false,
      } satisfies WorkspaceGitBranchResult;
    }
    throw new Error(`unexpected method: ${method}`);
  });

  const view = render(
    <TooltipProvider>
      <GitBranchPicker cwd="/repo-live/sub" variant="header" disabled disabledReason="running" />
    </TooltipProvider>,
  );
  await view.findByRole("button", { name: /master/ });

  // 模拟 Agent 在同仓库根目录切到新分支并触发失效
  currentBranch = "agent/fix-1";
  invalidateGitBranch("/repo-live");

  await waitFor(() => {
    expect(view.getByRole("button", { name: /agent\/fix-1/ })).toBeTruthy();
  });
});

it("欢迎页分支下拉支持进入新工作树表单、切换 Worktree 胶囊并支持一键清除", async () => {
  useSessions.setState({
    draftSession: {
      cwd: "/repo-wt",
      engine: "standard",
      permission: "full",
      autonomy: "default",
      plan: false,
      grill: "off",
      fast: false,
    },
  });
  callSpy.mockImplementation(async (method: string) => {
    if (method === "workspace/git_branch") {
      return {
        branch: "main",
        root: "/repo-wt",
        head_oid: "aaa1111",
        detached: false,
        unborn: false,
      } satisfies WorkspaceGitBranchResult;
    }
    if (method === "workspace/git_branches") {
      return {
        in_repo: true,
        root: "/repo-wt",
        current: "main",
        head_oid: "aaa1111",
        detached: false,
        unborn: false,
        status: { staged: 0, unstaged: 2, untracked: 0, conflicted: 0 },
        local: [{ name: "main", current: true }],
        remote: [],
      } satisfies WorkspaceGitBranchesResult;
    }
    throw new Error(`unexpected method: ${method}`);
  });

  const view = render(
    <TooltipProvider>
      <GitBranchPicker cwd="/repo-wt" variant="welcome" />
    </TooltipProvider>,
  );
  fireEvent.click(await view.findByRole("button", { name: /main/ }));

  const newWtBtn = await view.findByRole("button", { name: "Open in new worktree: main" });
  fireEvent.click(newWtBtn);

  const branchInput = await view.findByLabelText("Branch name");
  fireEvent.change(branchInput, { target: { value: "feat/my-wt" } });
  const carryCheckbox = view.getByRole("checkbox");
  fireEvent.click(carryCheckbox);

  fireEvent.click(view.getByRole("button", { name: "Use worktree" }));

  await waitFor(() => {
    expect(useSessions.getState().draftSession?.worktree).toEqual({
      baseBranch: "main",
      remote: false,
      branch: "feat/my-wt",
      carryDirty: true,
    });
    expect(view.getByRole("button", { name: /Worktree · feat\/my-wt/ })).toBeTruthy();
  });

  fireEvent.click(view.getByRole("button", { name: "Use local folder" }));
  await waitFor(() => {
    expect(useSessions.getState().draftSession?.worktree).toBeUndefined();
  });
});

it("同一目录有其他会话运行时，顶栏可新建工作树，取消不切换，确认只复制勾选项", async () => {
  const info: SessionInfo = {
    id: "idle",
    title: "待切换的会话",
    cwd: "/shared",
    model: "test/model",
    engine: "standard",
    autonomy: "default",
    permission: "full",
    plan_active: false,
    fast_mode: false,
    engine_locked: true,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
  useTranscript.getState().ensureView(info);
  const requests: WorkspaceWorktreeOpenParams[] = [];
  callSpy.mockImplementation(async (method: string, params?: unknown) => {
    if (method === "workspace/git_branch") return { branch: "main", root: info.cwd };
    if (method === "workspace/git_branches") {
      return {
        in_repo: true,
        root: info.cwd,
        current: "main",
        status: { staged: 0, unstaged: 1, untracked: 1, conflicted: 0 },
        busy_sessions: ["并行任务"],
        local: [{ name: "main", current: true }],
        remote: [{ name: "origin/base", remote: "origin", branch: "base" }],
      };
    }
    if (method === "workspace/worktree_open") {
      const request = params as WorkspaceWorktreeOpenParams;
      requests.push(request);
      if (!request.confirmation) {
        return {
          outcome: "needs_confirmation",
          revision: "v1",
          files: [
            { path: "src/app.ts", recorded: true, copy_id: "app" },
            { path: "notes.txt", recorded: false, copy_id: "notes" },
            { path: "conflict.ts", recorded: true },
          ],
        };
      }
      return { outcome: "opened", session: { ...info, cwd: "/worktree" } };
    }
    if (method === "workspace/worktree_list") return { worktrees: [] };
    throw new Error(`意外调用：${method}`);
  });
  const view = render(<GitBranchPicker cwd={info.cwd} variant="header" sessionId={info.id} />);
  const preview = async () => {
    fireEvent.click(await view.findByRole("button", { name: /main/ }));
    const open = await view.findByRole("button", { name: "Open in new worktree: origin/base" });
    fireEvent.click(view.getByRole("option", { name: /origin\/base/ }));
    expect(callSpy).not.toHaveBeenCalledWith("workspace/git_switch", expect.anything());
    fireEvent.click(open);
    fireEvent.change(await view.findByLabelText("Branch name"), { target: { value: "feat/task" } });
    fireEvent.click(view.getByRole("button", { name: "Use worktree" }));
    await view.findByRole("dialog", { name: "在新工作树中继续此会话？" });
  };
  await preview();
  expect(view.getByRole("checkbox", { name: "src/app.ts" }).getAttribute("aria-checked")).toBe(
    "true",
  );
  expect(view.getByRole("checkbox", { name: "notes.txt" }).getAttribute("aria-checked")).toBe(
    "false",
  );
  expect(view.getByRole("checkbox", { name: "conflict.ts" }).hasAttribute("disabled")).toBe(true);
  fireEvent.click(view.getByRole("button", { name: "Cancel" }));
  expect(requests).toHaveLength(1);
  expect(useTranscript.getState().bySession.idle.info.cwd).toBe(info.cwd);
  await preview();
  fireEvent.click(view.getByRole("button", { name: "Copy & switch" }));
  await waitFor(() => expect(useTranscript.getState().bySession.idle.info.cwd).toBe("/worktree"));
  expect(requests[2]).toEqual({
    session_id: info.id,
    base_branch: "origin/base",
    remote: true,
    branch: "feat/task",
    confirmation: { revision: "v1", copy_ids: ["app"] },
  });
  useTranscript.getState().drop(info.id);
});
