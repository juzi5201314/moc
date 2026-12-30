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
    label: "Cargo Target",
    description: "Cargo target sharing strategy",
    kind: {
      type: "choice",
      options: [
        { value: "shared_main", label: "Shared main target/" },
        { value: "cow_or_shared", label: "CoW clone (or shared)" },
        { value: "shared_pool", label: "Shared worktree pool" },
        { value: "isolated", label: "Isolated" },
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
    label: "Automatic Cleanup",
    description: "Automatically clean up eligible worktrees.",
    kind: { type: "bool" },
    advanced: false,
    tab: "worktree",
  },
  {
    path: ["worktree", "setup"],
    label: "Setup commands",
    description: "Commands to run after dependencies are ready.",
    kind: { type: "strings" },
    advanced: true,
    tab: "worktree",
  },
];

function makeDoc(): SettingsDocument {
  const worktree = {
    base_dir: "~/.moc/worktrees",
    cargo_target: "shared_main",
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
    expect(view.getByText("CoW supported (btrfs)")).toBeTruthy();
  });

  expect(view.getByText("Storage & Naming")).toBeTruthy();
  expect(view.getByText("Build & Dependencies")).toBeTruthy();
  expect(view.getByText("Files & Environment")).toBeTruthy();
  expect(view.getByText("Cleanup & Alerts")).toBeTruthy();
  fireEvent.click(view.getByRole("button", { expanded: false }));
  expect(view.getByText("Setup Commands")).toBeTruthy();

  fireEvent.click(view.getByRole("button", { name: "Manage worktrees" }));
  expect(useUi.getState().worktrees).toEqual({ open: true, cwd: "/repo/moc" });
});
