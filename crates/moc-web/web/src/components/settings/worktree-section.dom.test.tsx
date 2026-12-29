import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { ConfigField, SettingsDocument, WorkspaceWorktreeListResult } from "@/protocol/types";
import { useUi } from "@/store/ui";
import { useWorktrees } from "@/store/worktrees";
import { useSettings } from "./settings-store";
import { WorktreeSection } from "./worktree-section";

const initialSettings = useSettings.getState();
const initialUi = useUi.getState();
const initialLocale = useI18n.getState().locale;

const WORKTREE_FIELDS: ConfigField[] = [
  {
    path: ["worktree", "base_dir"],
    label: "Base dir",
    description: "Managed worktree root directory",
    kind: { type: "text" },
    advanced: false,
    tab: "worktree",
  },
  {
    path: ["worktree", "cargo_target"],
    label: "Cargo target",
    description: "Cargo target sharing strategy",
    kind: {
      type: "choice",
      options: [
        { value: "shared", label: "Shared" },
        { value: "isolated", label: "Isolated" },
        { value: "off", label: "Off" },
      ],
    },
    advanced: false,
    tab: "worktree",
  },
  {
    path: ["worktree", "copy_ignored"],
    label: "Copy ignored",
    description: "Gitignored files to copy",
    kind: { type: "strings" },
    advanced: false,
    tab: "worktree",
  },
  {
    path: ["worktree", "auto_gc_enabled"],
    label: "Auto GC",
    description: "Zero-risk auto cleanup",
    kind: { type: "bool" },
    advanced: false,
    tab: "worktree",
  },
  {
    path: ["worktree", "setup"],
    label: "Setup commands",
    description: "Post-hydration commands",
    kind: { type: "strings" },
    advanced: true,
    tab: "worktree",
  },
];

function makeDoc(): SettingsDocument {
  const worktree = {
    base_dir: "~/.moc/worktrees",
    cargo_target: "shared",
    copy_ignored: [".env"],
    auto_gc_enabled: true,
    setup: [],
  };
  return {
    path: "/home/alice/.moc/config.toml",
    revision: "1",
    document: { worktree },
    effective: { worktree },
    inherited: {},
    defaults: { worktree },
    fields: WORKTREE_FIELDS,
    provider_template: {},
    model_template: {},
  };
}

beforeEach(() => {
  useI18n.setState({ locale: "zh" });
  useSettings.setState({ scope: "global", cwd: "/repo/moc" });
  useWorktrees.setState({
    entries: [],
    warnings: null,
    cowSupported: null,
    fsLabel: null,
    totalDiskBytes: 0,
  });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useSettings.setState(initialSettings);
  useUi.setState(initialUi);
  useI18n.setState({ locale: initialLocale });
});

it("展示 Worktree 分组设置、CoW 探测徽章并支持直达工作树管理器", async () => {
  vi.spyOn(rpc, "call").mockImplementation(async (method: string) => {
    if (method === "workspace/worktree_list") {
      return {
        repo_root: "/repo/moc",
        cow_supported: true,
        fs_label: "btrfs",
        worktrees: [],
      } satisfies WorkspaceWorktreeListResult;
    }
    throw new Error(`unexpected method: ${method}`);
  });

  const view = render(<WorktreeSection doc={makeDoc()} fields={WORKTREE_FIELDS} />);

  await waitFor(() => {
    expect(view.getByText(/支持 CoW Reflink \(btrfs\)/)).toBeTruthy();
  });

  expect(view.getByText("存储与命名")).toBeTruthy();
  expect(view.getByText("编译与依赖缓存")).toBeTruthy();
  expect(view.getByText("文件、链接与环境变量")).toBeTruthy();
  expect(view.getByText("生命周期与自动回收")).toBeTruthy();
  fireEvent.click(view.getByRole("button", { expanded: false }));
  expect(view.getByText("初始化命令（高级）")).toBeTruthy();

  fireEvent.click(view.getByRole("button", { name: "打开工作树管理器" }));
  expect(useUi.getState().worktrees).toEqual({ open: true, cwd: "/repo/moc" });
});
