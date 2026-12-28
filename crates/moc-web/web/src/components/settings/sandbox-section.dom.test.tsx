import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import type { SettingsDocument } from "@/protocol/types";
import { SandboxSection } from "./sandbox-section";
import * as settingsStore from "./settings-store";
import { useSettings } from "./settings-store";

const initialSettings = useSettings.getState();
const initialLocale = useI18n.getState().locale;

function makeDoc(allowedDirs: string[] = [], allowedCommands: string[] = []): SettingsDocument {
  const sandbox = {
    default_mode: "workspace",
    network: true,
    on_denied: "ask",
    allow_unsandboxed: true,
    overlay_home: true,
    allowed_dirs: allowedDirs,
    allowed_commands: allowedCommands,
    extra_read_paths: [],
    extra_write_paths: [],
    deny_read_paths: [],
    deny_write_paths: [],
  };
  return {
    path: "/home/alice/.moc/config.toml",
    revision: "1",
    document: { sandbox: { allowed_dirs: allowedDirs, allowed_commands: allowedCommands } },
    effective: { sandbox },
    inherited: {},
    defaults: { sandbox: { ...sandbox, allowed_dirs: [], allowed_commands: [] } },
    fields: [],
    provider_template: {},
    model_template: {},
  };
}

beforeEach(() => {
  useI18n.setState({ locale: "zh" });
  useSettings.setState({ scope: "global", cwd: "/home/alice/project" });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useSettings.setState(initialSettings);
  useI18n.setState({ locale: initialLocale });
});

it("默认选中 Workspace，Landlock 只显示名称，工作区读取范围可切换", () => {
  const write = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const doc = makeDoc();
  const path = ["sandbox", "default_mode"];
  doc.fields = [
    {
      path,
      tab: "sandbox",
      advanced: false,
      label: "Default Mode",
      description: "新会话的初始隔离级别。",
      kind: {
        type: "choice",
        options: [
          { value: "full", label: "Full" },
          { value: "workspace", label: "Workspace" },
          { value: "workspace_only", label: "工作区 · 限制外部读取" },
          { value: "landlock", label: "Landlock" },
        ],
      },
    },
  ];
  const view = render(<SandboxSection doc={doc} fields={doc.fields} onlyMatched />);
  expect(view.getByRole("button", { name: "Workspace", pressed: true })).toBeTruthy();
  fireEvent.click(view.getByRole("button", { name: "Full" }));
  expect(write).toHaveBeenCalledWith(path, "full");
  const landlock = view.getByRole("button", { name: "Landlock" });
  expect(landlock.hasAttribute("title")).toBe(false);
  fireEvent.click(landlock);
  expect(write).toHaveBeenCalledWith(path, "landlock");

  doc.document = { sandbox: { default_mode: "workspace_only" } };
  view.rerender(<SandboxSection doc={doc} fields={doc.fields} onlyMatched />);
  expect(view.getByRole("button", { name: "Workspace", pressed: true })).toBeTruthy();
  fireEvent.click(view.getByRole("switch", { name: "限制外部读取", checked: true }));
  expect(write).toHaveBeenLastCalledWith(path, undefined);
});

it("支持添加允许目录、切换正则模式即时可视化、一键修复与实时试测", () => {
  const writeSpy = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const doc = makeDoc(["/tmp"], ["git push"]);

  const view = render(<SandboxSection doc={doc} fields={[]} cwd="/home/alice/project" />);

  // 展示当前工作区默认允许参照行与已有规则
  expect(view.getByText("/home/alice/project")).toBeTruthy();
  expect(view.getByText("/tmp")).toBeTruthy();
  expect(view.getByText("git push")).toBeTruthy();

  // 添加普通文件夹 ~/tmp
  const dirInput = view.getByPlaceholderText("例如 ~/tmp 或 /tmp") as HTMLInputElement;
  fireEvent.change(dirInput, { target: { value: "~/tmp" } });
  fireEvent.keyDown(dirInput, { key: "Enter" });
  expect(writeSpy).toHaveBeenCalledWith(["sandbox", "allowed_dirs"], ["/tmp", "~/tmp"]);

  // 切到正则模式（在命令卡片里测试）
  const regexButtons = view.getAllByRole("button", { name: "Regex" });
  fireEvent.click(regexButtons[1]);

  const cmdRegexInput = view.getByPlaceholderText(
    "例如 ^npm run (build|test)$",
  ) as HTMLInputElement;
  fireEvent.change(cmdRegexInput, { target: { value: "npm run (build|test)" } });

  // 应即时展示自然语言步骤流、未锚定提示与一键修复按钮；未锚定时复合链命中的同时仍受安全护栏拦截
  expect(view.getByText("规则拆解")).toBeTruthy();
  const tester = view.getByPlaceholderText(
    "输入任意命令即时测试，例如 npm run build",
  ) as HTMLInputElement;
  fireEvent.change(tester, { target: { value: "npm run build && rm -rf /tmp/a" } });
  expect(view.getByText("受保护")).toBeTruthy();

  // 一键锁定起止锚点后：复合链不再命中，合法单段命令放行
  const fixBtn = view.getByRole("button", { name: "锁定起止 (^…$)" });
  fireEvent.click(fixBtn);
  expect(cmdRegexInput.value).toBe("^npm run (build|test)$");
  expect(view.getByText("仍需确认")).toBeTruthy();

  fireEvent.change(tester, { target: { value: "npm run build" } });
  expect(view.getByText("默认放行")).toBeTruthy();

  // 提交正则命令：自动带 re: 前缀保存
  fireEvent.keyDown(cmdRegexInput, { key: "Enter" });
  expect(writeSpy).toHaveBeenCalledWith(
    ["sandbox", "allowed_commands"],
    ["git push", "re:^npm run (build|test)$"],
  );
});
