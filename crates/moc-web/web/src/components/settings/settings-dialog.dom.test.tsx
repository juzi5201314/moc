import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { SettingsDocument } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { browseInputHistory, recordInputHistory } from "@/store/input-history";
import { usePrefs } from "@/store/prefs";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { PluginsPage } from "./plugins-page";
import { KeyValueEditor, PricingEditor, ThinkingLevelsEditor } from "./provider-widgets";
import { SettingsDialog } from "./settings-dialog";
import { SettingsContent, SettingsFrame, settingsModule } from "./settings-loading";
import * as settingsStore from "./settings-store";
import { flushSettings, useSettings, writeField } from "./settings-store";

const initialConnection = useConnection.getState();
const initialSettings = useSettings.getState();
const initialUi = useUi.getState();
const initialPrefs = usePrefs.getState();
const initialLocale = useI18n.getState().locale;
const doc: SettingsDocument = {
  defaults: {},
  document: {},
  effective: {},
  fields: [],
  inherited: {},
  model_template: {},
  provider_template: {},
  path: `/long/${"workspace/".repeat(30)}web.toml`,
  revision: "1",
};

beforeEach(() => {
  useI18n.setState({ locale: "zh" });
  useUi.setState({ settings: { open: true, section: "general" } });
  useSettings.setState({ docs: {}, errors: {}, loading: {} });
});

afterEach(() => {
  cleanup();
  useConnection.setState(initialConnection);
  useSettings.setState(initialSettings);
  useUi.setState(initialUi);
  usePrefs.setState(initialPrefs);
  useI18n.setState({ locale: initialLocale });
});

function openDialog() {
  const result = render(
    <TooltipProvider>
      <SettingsFrame>
        <SettingsDialog />
      </SettingsFrame>
    </TooltipProvider>,
  );
  return within(result.getByRole("dialog"));
}

it("首次打开等待分包后聚焦搜索，关闭后焦点回到入口", async () => {
  const entry = document.createElement("button");
  document.body.append(entry);
  entry.focus();
  const chunk = Promise.withResolvers<typeof SettingsDialog>();
  const source = settingsModule(() => chunk.promise);
  try {
    render(
      <TooltipProvider>
        <SettingsFrame>
          <SettingsContent source={source} dialog>
            {(Settings) => <Settings />}
          </SettingsContent>
        </SettingsFrame>
      </TooltipProvider>,
    );
    await act(async () => chunk.resolve(SettingsDialog));
    expect(document.activeElement).toBe(screen.getByPlaceholderText("搜索设置"));
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(document.activeElement).toBe(entry));
  } finally {
    entry.remove();
  }
});

it("输入历史默认按工作区，允许切换范围和确认清空本浏览器记录", () => {
  const view = openDialog();
  const group = within(view.getByRole("group", { name: "Input history" }));
  expect(group.getByRole("button", { name: "Workspace", pressed: true })).toBeTruthy();
  fireEvent.click(group.getByRole("button", { name: "Global" }));
  expect(usePrefs.getState().historyScope).toBe("global");
  recordInputHistory("global", "/repo", "已提交");
  fireEvent.click(group.getByRole("button", { name: "Off" }));
  expect(usePrefs.getState().historyScope).toBe("off");
  fireEvent.click(view.getByRole("button", { name: "Clear" }));
  expect(view.getByText(/清除本浏览器所有工作区/)).toBeTruthy();
  fireEvent.click(view.getByRole("button", { name: "Confirm" }));
  expect(browseInputHistory("test", "global", "/repo", "up", 0)).toBeUndefined();
});

it("工作区自动排序默认关闭，可从设置搜索结果开启", () => {
  const view = openDialog();
  fireEvent.change(view.getByPlaceholderText("搜索设置"), { target: { value: "自动排序" } });
  fireEvent.click(view.getByRole("button", { name: /Auto-sort Workspaces/ }));
  const toggle = view.getByRole("switch", { name: "Auto-sort Workspaces", checked: false });
  fireEvent.click(toggle);
  expect(usePrefs.getState().autoSortWorkspaces).toBe(true);
});

it("搜索工作流可调整自动折叠范围，默认仅收起之前的轮次", () => {
  const view = openDialog();
  fireEvent.change(view.getByPlaceholderText("搜索设置"), { target: { value: "工作流" } });
  fireEvent.click(view.getByRole("button", { name: /Collapse Work/ }));
  const group = within(view.getByRole("group", { name: "Collapse Work" }));
  expect(group.getByRole("button", { name: "Previous Turns", pressed: true })).toBeTruthy();
  fireEvent.click(group.getByRole("button", { name: "Never" }));
  expect(usePrefs.getState().workCollapse).toBe("never");
  fireEvent.click(group.getByRole("button", { name: "All Turns" }));
  expect(usePrefs.getState().workCollapse).toBe("all");
});

it("分类在窄屏横向滚动，内容与控件占满一行，桌面保留侧栏布局", () => {
  const view = openDialog();
  const nav = view.getByRole("navigation");
  expect(nav.className).toContain("w-full");
  expect(nav.className).toContain("md:w-[220px]");
  expect(nav.parentElement?.className).toContain("flex-col");
  expect(nav.parentElement?.className).toContain("md:flex-row");
  expect(nav.querySelector(".overflow-x-auto")).not.toBeNull();
  const theme = view.getByRole("button", { name: "Dark" });
  expect(theme.parentElement?.className).toContain("max-w-full");
  expect(theme.parentElement?.className).toContain("flex-wrap");
  expect(theme.parentElement?.parentElement?.className).toContain("w-full");
  fireEvent.click(theme);
  expect(usePrefs.getState().theme).toBe("dark");
  expect(view.queryByText(/web\.toml/)).toBeNull();
  fireEvent.click(view.getByRole("combobox", { name: "Font" }));
  fireEvent.click(screen.getByRole("button", { name: "Serif" }));
  expect(usePrefs.getState().fontFamily).toBe("serif");
  fireEvent.click(view.getByRole("button", { name: "Reset Font" }));
  expect(usePrefs.getState().fontFamily).toBe("");
  expect(view.getByRole("combobox", { name: "Font" }).textContent).toContain("Auto");
  fireEvent.click(view.getByRole("combobox", { name: "Font" }));
  fireEvent.click(screen.getByRole("button", { name: "Noto Sans SC" }));
  expect(usePrefs.getState().fontFamily).toBe("noto-sans-sc");
  expect(view.getByRole("combobox", { name: "Font" }).textContent).toContain("Noto Sans SC");
  fireEvent.click(view.getByRole("combobox", { name: "Font" }));
  fireEvent.click(
    within(screen.getByText("Presets").parentElement as HTMLElement).getByRole("button", {
      name: "System",
    }),
  );
  expect(usePrefs.getState().fontFamily).toBe("system-ui");
  fireEvent.click(view.getByRole("combobox", { name: "Code Font" }));
  fireEvent.change(screen.getByPlaceholderText("JetBrains Mono, Menlo"), {
    target: { value: "Fira Code" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Apply" }));
  expect(usePrefs.getState().codeFontFamily).toBe("Fira Code");
  fireEvent.click(view.getByRole("button", { name: "Font Size: 增大字号" }));
  expect(usePrefs.getState().fontSize).toBe(15);
  fireEvent.click(view.getByRole("button", { name: "Reset Font Size" }));
  expect(usePrefs.getState().fontSize).toBe(14);
  fireEvent.click(view.getByRole("button", { name: "Code Font Size: 减小字号" }));
  expect(usePrefs.getState().codeFontSize).toBe(12);
  fireEvent.click(view.getByRole("button", { name: "Wide" }));
  expect(usePrefs.getState().chatWidth).toBe("wide");
  const widgetsSwitch = view.getByRole("switch", { name: "Interactive Widgets" });
  expect(usePrefs.getState().widgets).toBe(true);
  fireEvent.click(widgetsSwitch);
  expect(usePrefs.getState().widgets).toBe(false);
  const visualBoostSwitch = view.getByRole("switch", { name: "Visual Boost" });
  expect(usePrefs.getState().visualBoost).toBe(true);
  fireEvent.click(visualBoostSwitch);
  expect(usePrefs.getState().visualBoost).toBe(false);
  fireEvent.click(within(nav).getByRole("button", { name: "Keybindings" }));
  expect(view.getByRole("heading", { name: "Keybindings" })).toBeTruthy();
  expect(
    within(nav).getByRole("button", { name: "Keybindings" }).getAttribute("aria-current"),
  ).toBe("page");
});

it("空分区和读取错误仍可导航，供应商表单使用可收缩的单列布局", async () => {
  useSettings.setState({ docs: { global: doc } });
  const view = openDialog();
  const nav = within(view.getByRole("navigation"));
  fireEvent.click(nav.getByRole("button", { name: "Tools" }));
  expect(view.getByText("当前分区暂无可编辑的配置项。")).toBeTruthy();
  fireEvent.click(nav.getByRole("button", { name: "Providers" }));
  const input = await view.findByPlaceholderText("https://api.example.com/v1");
  expect(input.parentElement?.className).toContain("min-w-0");
  expect(input.parentElement?.parentElement?.className).toContain("grid-cols-1");
  expect(view.getByTitle(doc.path).className).toContain("min-w-0");
  fireEvent.change(view.getByPlaceholderText("搜索设置"), { target: { value: "no-match" } });
  expect(view.queryByPlaceholderText("https://api.example.com/v1")).toBeNull();
});

it("关闭报告采集时仍可从 Tools 打开历史报告", () => {
  const previousUrl = window.location.href;
  window.history.replaceState(null, "", "/?token=test");
  useSettings.setState({
    docs: {
      global: {
        ...doc,
        fields: [
          {
            tab: "Tools",
            path: ["tools", "report", "enabled"],
            label: "Enable report",
            description: "Collect tool reports",
            kind: { type: "bool" },
            advanced: false,
          },
        ],
      },
    },
  });
  try {
    const view = openDialog();
    fireEvent.click(within(view.getByRole("navigation")).getByRole("button", { name: "Tools" }));
    expect(view.getByRole("switch", { name: "Enable report" }).getAttribute("aria-checked")).toBe(
      "false",
    );
    fireEvent.click(view.getByRole("button", { name: "View reports" }));
    expect(window.location.pathname + window.location.search).toBe("/reports?token=test");
    expect(useUi.getState().settings.open).toBe(false);
  } finally {
    window.history.replaceState(null, "", previousUrl);
  }
});

it("加载失败或未连接时保留完整分类导航", () => {
  useSettings.setState({ errors: { global: "offline" } });
  const view = openDialog();
  const nav = within(view.getByRole("navigation"));
  fireEvent.click(nav.getByRole("button", { name: "Providers" }));
  expect(view.getByText(/offline/)).toBeTruthy();
  fireEvent.click(nav.getByRole("button", { name: "Worktrees" }));
  expect(view.getByRole("heading", { name: "Worktrees" })).toBeTruthy();
  fireEvent.click(nav.getByRole("button", { name: "General" }));
  expect(view.getByRole("button", { name: "Dark" })).toBeTruthy();
});

it("新建供应商支持预设自动填充、URL 协议校验与 API Key 显隐/env 徽标", async () => {
  useSettings.setState({ docs: { global: doc } });
  const view = openDialog();
  const nav = within(view.getByRole("navigation"));
  fireEvent.click(nav.getByRole("button", { name: "Providers" }));

  // 点击 OpenAI 预设自动填入 ID / URL / env:OPENAI_API_KEY，且 env: 引用默认明文并带 ENV 徽标
  fireEvent.click(await view.findByRole("button", { name: "OpenAI" }));
  const urlInput = view.getByPlaceholderText("https://api.example.com/v1") as HTMLInputElement;
  expect(urlInput.value).toBe("https://api.openai.com/v1");
  const keyInput = view.getByDisplayValue("env:OPENAI_API_KEY") as HTMLInputElement;
  expect(keyInput.type).toBe("text");
  expect(view.getByText("env")).toBeTruthy();

  // 改为字面密钥后默认隐藏，点击显隐按钮切换为 text
  fireEvent.change(keyInput, { target: { value: "sk-live-secret" } });
  expect(keyInput.type).toBe("password");
  fireEvent.click(view.getByRole("button", { name: "Show API Key" }));
  expect(keyInput.type).toBe("text");

  // 输入缺少协议头的 URL 时前端立即给出错误提示
  fireEvent.change(urlInput, { target: { value: "api.openai.com/v1" } });
  expect(view.getByText("Base URL 必须以 http:// 或 https:// 开头。")).toBeTruthy();
});

it("搜索可直达供应商与模型，详情支持模型钻取、通配默认规则与按需添加参数", async () => {
  const providerDoc: SettingsDocument = {
    ...doc,
    document: {
      providers: {
        acme: {
          api: "openai_responses",
          base_url: "https://acme.example/v1",
          models: {
            "gpt-5": {
              context_window: 400000,
              reasoning: true,
              thinking_levels: ["low", "high"],
            },
          },
        },
      },
      defaults: {
        models: {
          "gpt-*": { context_window: 200000 },
        },
      },
    },
    effective: {
      providers: {
        acme: {
          api: "openai_responses",
          base_url: "https://acme.example/v1",
          max_concurrency: 6,
          models: {
            "gpt-5": {
              max_concurrency: 0,
              timeout_secs: 120,
              context_window: 400000,
              reasoning: true,
              websocket: false,
              thinking_levels: ["low", "high"],
            },
          },
        },
      },
      defaults: {
        models: {
          "gpt-*": { context_window: 200000 },
        },
      },
    },
    fields: [
      {
        tab: "providers",
        path: ["providers", "acme", "api"],
        label: "API",
        description: "Protocol",
        kind: {
          type: "choice",
          options: [
            { value: "openai_chat", label: "OpenAI Chat" },
            { value: "openai_responses", label: "OpenAI Responses" },
          ],
        },
        advanced: false,
      },
      {
        tab: "providers",
        path: ["providers", "acme", "models", "gpt-5", "max_concurrency"],
        label: "Max Concurrency",
        description: "模型并发上限",
        kind: { type: "integer" },
        advanced: false,
      },
      {
        tab: "providers",
        path: ["providers", "acme", "models", "gpt-5", "timeout_secs"],
        label: "Request Timeout (s)",
        description: "请求超时",
        kind: { type: "number" },
        advanced: false,
      },
      {
        tab: "providers",
        path: ["providers", "acme", "models", "gpt-5", "context_window"],
        label: "context_window",
        description: "Context window",
        kind: { type: "integer" },
        advanced: false,
      },
      {
        tab: "providers",
        path: ["providers", "acme", "models", "gpt-5", "thinking_levels"],
        label: "thinking_levels",
        description: "Thinking levels",
        kind: { type: "strings" },
        advanced: false,
      },
      {
        tab: "providers",
        path: ["providers", "acme", "models", "gpt-5", "websocket"],
        label: "WebSocket",
        description: "Codex Responses WebSocket v2",
        kind: { type: "bool" },
        advanced: false,
      },
      {
        tab: "providers",
        path: ["providers", "acme", "models", "gpt-5", "pricing"],
        label: "pricing",
        description: "Pricing",
        kind: { type: "json" },
        advanced: false,
      },
      {
        tab: "providers",
        path: [
          "providers",
          "acme",
          "models",
          "gpt-5",
          "compat",
          "extra_body",
          "reasoning",
          "summary",
        ],
        label: "reasoning.summary",
        description: "Reasoning summary",
        kind: {
          type: "choice",
          options: ["auto", "concise", "detailed"].map((value) => ({ value, label: value })),
        },
        advanced: true,
      },
      {
        tab: "providers",
        path: [
          "providers",
          "acme",
          "models",
          "gpt-5",
          "compat",
          "extra_body",
          "parallel_tool_calls",
        ],
        label: "parallel_tool_calls",
        description: "Parallel tool calls",
        kind: { type: "optional_bool" },
        advanced: true,
      },
    ],
  };
  useSettings.setState({ docs: { global: providerDoc } });
  const view = openDialog();

  // 全局搜索命中供应商与模型并直接跳转至模型编辑器
  fireEvent.change(view.getByPlaceholderText("搜索设置"), { target: { value: "gpt-5" } });
  fireEvent.click(view.getByRole("button", { name: /acme \/ gpt-5/ }));
  expect(await view.findByRole("heading", { name: "gpt-5" })).toBeTruthy();
  const websocket = view.getByRole("switch", { name: "WebSocket" });
  expect(websocket.getAttribute("aria-checked")).toBe("false");
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  try {
    fireEvent.click(websocket);
    expect(save).toHaveBeenCalledWith(["providers", "acme", "models", "gpt-5", "websocket"], true);
  } finally {
    save.mockRestore();
  }
  // 定价结构化 4 格输入存在，不再是 JSON 文本框
  expect(view.getByLabelText("pricing input")).toBeTruthy();
  // 思考等级芯片可见（已选展示为芯片，未选内置等级可点击添加）
  expect(view.getByText("high")).toBeTruthy();
  expect(view.getByRole("button", { name: /medium/ })).toBeTruthy();
  expect(view.getByRole("button", { name: "persistent" }).getAttribute("aria-pressed")).toBe(
    "false",
  );

  fireEvent.click(view.getByRole("button", { name: "Runtime" }));
  expect(view.getByText(/供应商总并发上限为 6/)).toBeTruthy();
  expect(view.getByLabelText("Max Concurrency").getAttribute("placeholder")).toBe("0");
  expect(view.getByLabelText("Request Timeout (s)").getAttribute("placeholder")).toBe("120");

  // 常用参数直接显示，其他未配置的参数仍按需添加。
  fireEvent.click(view.getByRole("button", { name: "Params & Headers" }));
  expect(view.getByText("Reasoning summary")).toBeTruthy();
  expect(view.getByRole("button", { name: "auto", pressed: true })).toBeTruthy();
  expect(view.queryByRole("button", { name: "Default" })).toBeNull();
  expect(view.queryByText("Parallel tool calls")).toBeNull();
  fireEvent.click(view.getByRole("button", { name: "Add parameter" }));
  fireEvent.click(screen.getByRole("button", { name: /parallel_tool_calls/ }));
  expect(view.getByRole("group", { name: "parallel_tool_calls" })).toBeTruthy();

  // 切到通配默认规则视图可见已有规则
  fireEvent.click(view.getByRole("button", { name: /Defaults/ }));
  expect(view.getByText("gpt-*")).toBeTruthy();
});

it("off 可作为默认思考等级，也可以从候选中移除", async () => {
  const path = ["providers", "acme", "models", "chat", "thinking_levels"];
  const editor = (explicit?: string[]) => (
    <ThinkingLevelsEditor
      path={path}
      responses={false}
      explicit={explicit}
      fallback={undefined}
      onError={() => undefined}
    />
  );
  const restore = stubModelPicker();
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  try {
    const view = render(editor());
    const off = () => view.getByRole("button", { name: "off" });
    expect(off().getAttribute("aria-pressed")).toBe("true");
    expect(view.getByRole("combobox").textContent).toBe("low");
    view.rerender(editor(["high", "off"]));
    fireEvent.keyDown(view.getByRole("combobox"), { key: "Enter" });
    fireEvent.click(await screen.findByRole("option", { name: "off" }));
    expect(save).toHaveBeenLastCalledWith(path, ["off", "high"]);
    view.rerender(editor(["off", "high"]));
    fireEvent.click(off());
    expect(save).toHaveBeenLastCalledWith(path, ["high"]);
    view.rerender(editor(["high"]));
    expect(off().getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(off());
    expect(save).toHaveBeenLastCalledWith(path, ["high", "off"]);
  } finally {
    save.mockRestore();
    restore();
  }
});

it("所有 Responses 模型均可手动添加和取消 persistent，默认不选", () => {
  const path = ["providers", "acme", "models", "gpt-6.3-astra", "thinking_levels"];
  const editor = (responses: boolean, explicit?: string[]) => (
    <ThinkingLevelsEditor
      path={path}
      responses={responses}
      explicit={explicit}
      fallback={undefined}
      onError={() => undefined}
    />
  );
  const view = render(editor(true));
  const option = () => view.getByRole("button", { name: "persistent" });
  expect(option().getAttribute("aria-pressed")).toBe("false");
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  try {
    fireEvent.click(option());
    const levels = save.mock.calls[0][1] as string[];
    expect(levels.at(-1)).toBe("persistent");
    view.rerender(editor(true, levels));
    expect(option().getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(option());
    expect(save).toHaveBeenLastCalledWith(path, undefined);
    view.rerender(editor(true));
    expect(option().getAttribute("aria-pressed")).toBe("false");
    view.rerender(editor(false));
    expect(view.queryByRole("button", { name: "persistent" })).toBeNull();
  } finally {
    save.mockRestore();
  }
});

it("未改动定价、键值表或重复点击当前语言时不触发配置保存", () => {
  const callSpy = vi.spyOn(rpc, "call").mockResolvedValue({ kind: "settings", data: doc });
  try {
    const langDoc: SettingsDocument = {
      ...doc,
      document: { language: "zh" },
      effective: { language: "zh" },
      fields: [
        {
          tab: "general",
          path: ["language"],
          label: "Language",
          description: "UI language",
          kind: { type: "text" },
          advanced: false,
        },
      ],
    };
    useSettings.setState({ docs: { global: langDoc } });
    const view = openDialog();
    fireEvent.click(view.getByRole("button", { name: "中文" }));
    expect(callSpy).not.toHaveBeenCalled();

    const { getByLabelText, getByDisplayValue } = render(
      <>
        <PricingEditor
          path={["providers", "acme", "models", "gpt-5", "pricing"]}
          explicit={{ input: 1.5, output: 6 }}
          fallback={undefined}
          onError={() => undefined}
        />
        <KeyValueEditor
          path={["providers", "acme", "headers"]}
          explicit={{ "X-Test": "1" }}
          fallback={undefined}
        />
      </>,
    );
    const priceInput = getByLabelText("pricing input");
    fireEvent.focus(priceInput);
    fireEvent.blur(priceInput);
    const headerVal = getByDisplayValue("1");
    fireEvent.focus(headerVal);
    fireEvent.blur(headerVal);
    expect(callSpy).not.toHaveBeenCalled();
  } finally {
    callSpy.mockRestore();
  }
});

it("定价编辑支持失焦保存单项、保留非法草稿并联动回显在线匹配价", () => {
  const path = ["providers", "acme", "models", "gpt-5", "pricing"];
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const onError = vi.fn();
  const autoPricing = { input: 2.5, output: 15, cache_read: 0.25 };
  const autoOrigin = { source: "models.dev", matched_id: "openai/gpt-5" };
  try {
    // 1. 无在线匹配：从 input 失焦切到 output 不清空、不报成对必填错，且立即保存单项。
    const unmatched = (explicit?: Record<string, number>) => (
      <PricingEditor path={path} explicit={explicit} fallback={undefined} onError={onError} />
    );
    const view = render(unmatched());
    const input = () => view.getByLabelText("pricing input") as HTMLInputElement;
    const output = () => view.getByLabelText("pricing output") as HTMLInputElement;
    expect(input().placeholder).toBe("0");
    expect(output().placeholder).toBe("0");

    fireEvent.focus(input());
    fireEvent.change(input(), { target: { value: "1.5" } });
    fireEvent.blur(input());
    expect(save).toHaveBeenLastCalledWith(path, { input: 1.5 });
    expect(onError).toHaveBeenLastCalledWith(null);
    view.rerender(unmatched({ input: 1.5 }));
    expect(input().value).toBe("1.5");

    // 2. 非法输入失焦时保留用户输入的文本并提示错误。
    fireEvent.focus(output());
    fireEvent.change(output(), { target: { value: "-1" } });
    fireEvent.blur(output());
    expect(output().value).toBe("-1");
    expect(onError).toHaveBeenLastCalledWith("请输入非负数。");
    expect(save).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(output(), { key: "Escape" });
    expect(output().value).toBe("");
    expect(onError).toHaveBeenLastCalledWith(null);

    // 3. 在线匹配价默认直接显示，仅改 input 只覆写 input，清空可恢复自动值。
    save.mockClear();
    const matched = (explicit?: Record<string, number>) => (
      <PricingEditor
        path={path}
        explicit={explicit}
        fallback={undefined}
        autoPricing={autoPricing}
        autoOrigin={autoOrigin}
        onError={onError}
      />
    );
    view.rerender(matched());
    expect(input().value).toBe("2.5");
    expect(output().value).toBe("15");
    expect((view.getByLabelText("pricing cache_read") as HTMLInputElement).value).toBe("0.25");
    expect(view.getByText(/models\.dev.*openai\/gpt-5/)).toBeTruthy();

    fireEvent.focus(input());
    fireEvent.change(input(), { target: { value: "1.8" } });
    fireEvent.blur(input());
    expect(save).toHaveBeenLastCalledWith(path, { input: 1.8 });

    view.rerender(matched({ input: 1.8 }));
    expect(input().value).toBe("1.8");
    expect(output().value).toBe("15");
    expect(view.getByText(/models\.dev.*openai\/gpt-5/)).toBeTruthy();

    fireEvent.focus(input());
    fireEvent.change(input(), { target: { value: "" } });
    fireEvent.blur(input());
    expect(save).toHaveBeenLastCalledWith(path, undefined);
  } finally {
    save.mockRestore();
  }
});

it("通配默认规则支持在列表与详情中重命名并保留原配置，未改动不保存、重名禁用保存", async () => {
  const initialModels = {
    "claude-*": { context_window: 200_000 },
    "gpt-6*": { context_window: 400_000, reasoning: true },
  };
  let rev = 1;
  const savedDocs: Record<string, unknown>[] = [];
  const callSpy = vi.spyOn(rpc, "call").mockImplementation(async (_method, params) => {
    const action = params as { action: string; document?: Record<string, unknown> };
    if (action.action === "save" && action.document) {
      rev += 1;
      savedDocs.push(action.document);
      return {
        kind: "settings",
        data: {
          ...doc,
          document: action.document,
          effective: action.document,
          revision: String(rev),
        },
      };
    }
    return { kind: "settings", data: doc };
  });
  try {
    const defaultsDoc: SettingsDocument = {
      ...doc,
      document: { defaults: { models: initialModels } },
      effective: { defaults: { models: initialModels } },
    };
    useSettings.setState({ docs: { global: defaultsDoc } });
    const view = openDialog();
    const nav = within(view.getByRole("navigation"));
    fireEvent.click(nav.getByRole("button", { name: "Providers" }));
    fireEvent.click(await view.findByRole("button", { name: /Defaults/ }));

    // 列表行内点击重命名：未改动直接保存不发请求
    const renameButtons = view.getAllByRole("button", { name: "Rename pattern" });
    fireEvent.click(renameButtons[1]);
    const rowInput = view.getByRole("textbox", { name: "Rename pattern" }) as HTMLInputElement;
    expect(rowInput.value).toBe("gpt-6*");
    fireEvent.click(view.getByRole("button", { name: "Save" }));
    expect(callSpy).not.toHaveBeenCalled();

    // 改成已存在模式时按钮禁用并提示 Exists
    fireEvent.click(view.getAllByRole("button", { name: "Rename pattern" })[1]);
    fireEvent.change(view.getByRole("textbox", { name: "Rename pattern" }), {
      target: { value: "claude-*" },
    });
    const existsBtn = view.getByRole("button", { name: "Exists" }) as HTMLButtonElement;
    expect(existsBtn.disabled).toBe(true);

    // 改为新模式 gpt-5* 并保存：保留原字段并移除旧键
    fireEvent.change(view.getByRole("textbox", { name: "Rename pattern" }), {
      target: { value: "gpt-5*" },
    });
    fireEvent.click(view.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(view.getByText("gpt-5*")).toBeTruthy());
    expect(view.queryByText("gpt-6*")).toBeNull();
    expect(savedDocs[0]).toEqual({
      defaults: {
        models: {
          "claude-*": { context_window: 200_000 },
          "gpt-5*": { context_window: 400_000, reasoning: true },
        },
      },
    });

    // 进入规则详情页后同样支持重命名，且停留在详情页显示新标题
    fireEvent.click(view.getByRole("button", { name: /gpt-5\*/ }));
    expect(view.getByRole("heading", { name: "gpt-5*" })).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: "Rename pattern" }));
    const detailInput = view.getByRole("textbox", { name: "Rename pattern" }) as HTMLInputElement;
    fireEvent.change(detailInput, { target: { value: "gpt-5.*" } });
    fireEvent.keyDown(detailInput, { key: "Enter" });
    await waitFor(() => expect(view.getByRole("heading", { name: "gpt-5.*" })).toBeTruthy());
    expect(savedDocs[1]).toEqual({
      defaults: {
        models: {
          "claude-*": { context_window: 200_000 },
          "gpt-5.*": { context_window: 400_000, reasoning: true },
        },
      },
    });
  } finally {
    callSpy.mockRestore();
  }
});

it("从项目设置进入 Network 只写全局，非法代理地址不会发出保存请求", async () => {
  const path = ["network", "mcp"];
  const global: SettingsDocument = {
    ...doc,
    inherited: { network: { mcp: "inherit" } },
    fields: [
      {
        tab: "Network",
        path,
        label: "MCP",
        description: "MCP 服务代理",
        advanced: false,
        kind: {
          type: "choice",
          options: [
            { value: "inherit", label: "Inherit Default" },
            { value: "system", label: "System Proxy" },
            { value: "direct", label: "Direct" },
          ],
        },
      },
    ],
  };
  useSettings.setState({ scope: "project", docs: { global, project: doc } });
  const restore = stubModelPicker();
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  try {
    const view = openDialog();
    fireEvent.click(view.getByRole("button", { name: "Network" }));
    const trigger = view.getByRole("combobox", { name: "MCP" });
    expect(trigger.textContent).toContain("Inherit Default");
    fireEvent.keyDown(trigger, { key: "Enter" });
    fireEvent.click(await screen.findByRole("option", { name: "Fixed Proxy…" }));
    const input = view.getByLabelText("MCP proxy URL");
    fireEvent.change(input, { target: { value: "http://user:password@proxy.test:8080" } });
    fireEvent.blur(input);
    expect(save).not.toHaveBeenCalled();
    expect(view.getByText(/请输入不含凭据/)).toBeTruthy();
    const url = "socks5h://127.0.0.1:1080";
    fireEvent.change(input, { target: { value: url } });
    fireEvent.blur(input);
    expect(save).toHaveBeenCalledWith(path, url, "global");
    expect(useSettings.getState().scope).toBe("project");
  } finally {
    save.mockRestore();
    restore();
  }
});

it("tools.bash.shell 下拉展示已探测 shell 与末项自定义输入框，并在选择后当场检测可用性", async () => {
  const shellDoc: SettingsDocument = {
    ...doc,
    defaults: { tools: { bash: { shell: "auto" } } },
    effective: { tools: { bash: { shell: "auto" } } },
    inherited: { tools: { bash: { shell: "auto" } } },
    fields: [
      {
        tab: "Tools",
        path: ["tools", "bash", "shell"],
        label: "Shell",
        description: "Shell used by bash tool.",
        kind: {
          type: "choice",
          options: [{ value: "auto", label: "Auto" }],
        },
        advanced: false,
      },
    ],
  };
  useSettings.setState({ docs: { global: shellDoc }, cwd: "/work" });

  const tested: string[] = [];
  const choices = Promise.withResolvers<unknown>();
  const savedDocs: Record<string, unknown>[] = [];
  const callSpy = vi
    .spyOn(rpc, "call")
    .mockImplementation(async (method: string, params?: unknown) => {
      if (method === "config/manage") {
        const action = params as {
          action: string;
          shell?: string;
          document?: Record<string, unknown>;
        };
        if (action.action === "executable_choices") return choices.promise;
        if (action.action === "test_shell") {
          tested.push(action.shell ?? "");
          if (action.shell === "/bad/shell") {
            return {
              kind: "shell_test",
              data: { ok: false, message: "找不到指定的 shell：/bad/shell" },
            };
          }
          return {
            kind: "shell_test",
            data: {
              ok: true,
              kind: "fish",
              path: action.shell,
              message: `可用：fish（${action.shell}）`,
            },
          };
        }
        if (action.action === "save") {
          savedDocs.push(action.document ?? {});
          return {
            kind: "settings",
            data: {
              ...shellDoc,
              revision: String(savedDocs.length + 1),
              document: action.document ?? {},
              effective: action.document ?? {},
            },
          };
        }
      }
      return { kind: "updated", data: "" };
    });

  try {
    const view = openDialog();
    const nav = within(view.getByRole("navigation"));
    fireEvent.click(nav.getByRole("button", { name: "Tools" }));

    const trigger = view.getByRole("combobox", { name: "Shell" });
    expect(callSpy).not.toHaveBeenCalled();
    fireEvent.click(trigger);
    expect(callSpy).toHaveBeenCalledWith("config/manage", {
      action: "executable_choices",
      kind: "shell",
      refresh: false,
    });
    expect(screen.queryByText("正在查找可用的 Shell…")).toBeNull();
    const customInput = screen.getByLabelText<HTMLInputElement>("Custom Shell Path");
    customInput.focus();
    fireEvent.change(customInput, { target: { value: "/opt/bin" } });
    expect(await screen.findByText("正在查找可用的 Shell…")).toBeTruthy();
    choices.resolve({
      kind: "executable_choices",
      data: [
        { value: "auto", label: "Auto（bash (/bin/bash)）" },
        { value: "/bin/bash", label: "bash (/bin/bash)" },
        { value: "/bin/zsh", label: "zsh (/bin/zsh)" },
      ],
    });
    expect(await screen.findByText("/bin/bash")).toBeTruthy();
    expect(screen.getByText("/bin/zsh")).toBeTruthy();
    expect(document.activeElement).toBe(customInput);
    expect(customInput.value).toBe("/opt/bin");
    expect(screen.queryByText("正在查找可用的 Shell…")).toBeNull();

    // 输入不可用路径：当场检测失败、不保存且提示错误
    fireEvent.change(customInput, { target: { value: "/bad/shell" } });
    fireEvent.keyDown(customInput, { key: "Enter" });
    await waitFor(() =>
      expect(document.body.textContent).toContain("找不到指定的 shell：/bad/shell"),
    );
    expect(tested).toEqual(["/bad/shell"]);
    expect(savedDocs).toHaveLength(0);

    // 改为可用路径：检测通过并保存配置
    fireEvent.change(customInput, { target: { value: "/opt/bin/fish" } });
    fireEvent.keyDown(customInput, { key: "Enter" });
    await waitFor(() => expect(savedDocs).toHaveLength(1));
    expect(tested).toEqual(["/bad/shell", "/opt/bin/fish"]);
    expect(savedDocs[0]).toEqual({ tools: { bash: { shell: "/opt/bin/fish" } } });
    expect(view.getByText("可用：fish（/opt/bin/fish）")).toBeTruthy();
  } finally {
    callSpy.mockRestore();
  }
});

function stubModelPicker() {
  const prevScrollIntoView = Object.getOwnPropertyDescriptor(
    HTMLElement.prototype,
    "scrollIntoView",
  );
  vi.stubGlobal("matchMedia", () => ({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
  }));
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
  return () => {
    vi.unstubAllGlobals();
    if (prevScrollIntoView)
      Object.defineProperty(HTMLElement.prototype, "scrollIntoView", prevScrollIntoView);
    else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
  };
}

it("Swarm 按类型显示继承的角色，跨角色选择保存引用并排除本地标题", async () => {
  const restore = stubModelPicker();
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const path = ["swarm", "models", "review"];
  const project: SettingsDocument = {
    ...doc,
    inherited: { swarm: { models: { review: "role:browser" } } },
    effective: { models: { roles: { explore: "p/m:high", browser: "inherit", title: "local" } } },
    fields: [
      {
        tab: "Swarm",
        path,
        label: "Review",
        description: "",
        kind: { type: "text" },
        advanced: false,
      },
    ],
  };
  useSettings.setState({ docs: { project }, scope: "project", cwd: "/work" });
  useUi.setState({ settings: { open: true, section: "swarm" } });
  try {
    const picker = openDialog().getByRole("button", { name: "Review" });
    expect(picker.textContent).toContain("@Browser");
    fireEvent.click(picker);
    const explore = await screen.findByRole("option", { name: "@Explorer" });
    expect(screen.queryByText("@Session Title")).toBeNull();
    expect(screen.getByRole("option", { name: "inherit" })).toBeTruthy();
    fireEvent.click(explore);
    expect(save).toHaveBeenCalledWith(path, "role:explore");
  } finally {
    save.mockRestore();
    restore();
  }
});

it("Roles 排除循环引用和非对话角色，保存角色引用而非解析后的模型", async () => {
  const restore = stubModelPicker();
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const roles = {
    explore: "role:browser",
    browser: "role:plan_reviewer",
    plan_reviewer: "inherit",
    title: "local",
    boost_worker: "role:boost_improver",
    boost_improver: "p/m:high",
    image_gen: "p/image",
  };
  const global: SettingsDocument = {
    ...doc,
    document: { models: { roles } },
    // 项目覆盖 Explore 后，全局配置中的循环仍须识别。
    effective: { models: { roles: { ...roles, explore: "p/m:low" } } },
    fields: Object.keys(roles).map((key) => ({
      tab: "Models",
      path: ["models", "roles", key],
      label: key,
      description: "",
      kind: { type: "text" },
      advanced: false,
    })),
  };
  useSettings.setState({ docs: { global }, scope: "global", cwd: "/work" });
  useUi.setState({ settings: { open: true, section: "roles" } });
  try {
    const view = openDialog();
    expect(view.getByRole("button", { name: "explore" }).textContent).toBe("@browser");
    expect(view.getByRole("button", { name: "title" }).textContent).toBe("Local Rules");
    const reviewer = view.getByRole("button", { name: "plan_reviewer" });
    expect(reviewer.textContent).toBe("inherit");
    fireEvent.click(reviewer);
    const worker = await screen.findByRole("option", { name: "@boost_worker" });
    for (const key of ["plan_reviewer", "explore", "browser", "title", "image_gen"]) {
      expect(screen.queryByRole("option", { name: `@${key}` })).toBeNull();
    }
    fireEvent.click(worker);
    expect(save).toHaveBeenCalledWith(["models", "roles", "plan_reviewer"], "role:boost_worker");
  } finally {
    save.mockRestore();
    restore();
  }
});

it.each([
  ["global", undefined, "Off", "d/a/b.1:high", "d/a/b.1:high"],
  ["global", "d/a/b.1:high", "d/a/b.1:high", "p/m:off", "p/m:off"],
  ["global", "p/m:off", "p/m:off", "Reset", undefined],
  ["project", "p/m:off", "p/m:off", "Off", "none"],
  ["project", "none", "Off", "继承全局 (p/m:off)", undefined],
] as const)(
  "压缩辅助编辑 %s 层 %s 不混用项目覆盖",
  async (scope, current, label, option, value) => {
    const path = ["models", "roles", "compaction_evidence"];
    const inherited = { models: { roles: { compaction_evidence: "p/m:off" } } };
    const view: SettingsDocument = {
      ...doc,
      inherited,
      document: current ? { models: { roles: { compaction_evidence: current } } } : {},
      effective: {
        ...inherited,
        providers: {
          p: { api: "openai_chat", models: { m: {}, "m:off": { decision: true } } },
          d: { api: "decisions", models: { "a/b.1:high": {}, hidden: { enabled: false } } },
        },
      },
      fields: [
        {
          tab: "Models",
          path,
          label: "Evidence",
          description: "",
          kind: { type: "text" },
          advanced: false,
        },
      ],
    };
    useSettings.setState({ docs: { global: view, project: view }, scope, cwd: "/work" });
    useUi.setState({ settings: { open: true, section: "roles" } });
    const restore = stubModelPicker();
    const save = vi.spyOn(rpc, "call").mockResolvedValue({ kind: "settings", data: view });
    try {
      const dialog = openDialog();
      const trigger = dialog.getByRole("combobox", { name: "Evidence" });
      expect(trigger.textContent).toBe(label);
      if (option === "Reset") {
        await act(async () => {
          fireEvent.click(dialog.getByRole("button", { name: "Reset" }));
        });
      } else {
        fireEvent.keyDown(trigger, { key: "Enter" });
        const choice = await screen.findByRole("option", { name: option });
        expect(screen.queryByRole("option", { name: "p/m" })).toBeNull();
        expect(screen.queryByRole("option", { name: "d/hidden" })).toBeNull();
        await act(async () => {
          fireEvent.click(choice);
        });
      }
      expect(save).toHaveBeenCalledWith("config/manage", {
        action: "save",
        scope,
        cwd: "/work",
        revision: view.revision,
        document: value ? { models: { roles: { compaction_evidence: value } } } : {},
      });
    } finally {
      save.mockRestore();
      restore();
    }
  },
);

it("Roles 中显式关闭和默认关闭都显示 Off，菜单仍能恢复继承", async () => {
  const restore = stubModelPicker();
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const roles = { explore: "inherit", approval: "none", image_gen: "none" };
  const global: SettingsDocument = {
    ...doc,
    inherited: { models: { roles } },
    document: { models: { roles: { explore: "none" } } },
    effective: { models: { roles: { ...roles, explore: "none" } } },
    fields: Object.keys(roles).map((key) => ({
      tab: "Models",
      path: ["models", "roles", key],
      label: key,
      description: "",
      kind: { type: "text" },
      advanced: false,
    })),
  };
  useSettings.setState({ docs: { global }, scope: "global" });
  useUi.setState({ settings: { open: true, section: "roles" } });
  try {
    const view = openDialog();
    const explore = view.getByRole("button", { name: "explore" });
    expect(explore.textContent).toBe("Off");
    expect(view.getByRole("button", { name: "approval" }).textContent).toBe("Off");
    expect(view.getByRole("combobox", { name: "image_gen" }).textContent).toBe("Off");
    fireEvent.click(explore);
    expect(await screen.findByRole("option", { name: "Off" })).toBeTruthy();
    fireEvent.click(screen.getByRole("option", { name: "inherit" }));
    expect(save).toHaveBeenCalledWith(["models", "roles", "explore"], undefined);
  } finally {
    save.mockRestore();
    restore();
  }
});

it("Roles 在标题模型下方显示主模型回退开关并保存布尔值", () => {
  const restore = stubModelPicker();
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const path = ["models", "roles", "title_fallback_to_main"];
  const defaults = { models: { roles: { title: "inherit", title_fallback_to_main: false } } };
  const global: SettingsDocument = {
    ...doc,
    defaults,
    inherited: defaults,
    effective: defaults,
    fields: [
      {
        tab: "Models",
        path: ["models", "roles", "title"],
        label: "Session Title",
        description: "",
        kind: { type: "text" },
        advanced: false,
      },
      {
        tab: "Models",
        path,
        label: "Title Fallback",
        description: "",
        kind: { type: "bool" },
        advanced: false,
      },
    ],
  };
  useSettings.setState({ docs: { global }, scope: "global" });
  useUi.setState({ settings: { open: true, section: "roles" } });
  try {
    const view = openDialog();
    const picker = view.getByRole("button", { name: "Session Title" });
    expect(picker.textContent).toBe("inherit");
    const toggle = view.getByRole("switch", { name: "Title Fallback" });
    expect(picker.compareDocumentPosition(toggle) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(toggle);
    expect(save).toHaveBeenCalledWith(path, true);
  } finally {
    save.mockRestore();
    restore();
  }
});
it("Browser 与 Roles 同步模型，校验浏览器路径时切换范围不串写", async () => {
  const restore = stubModelPicker();
  const browserDoc: SettingsDocument = {
    ...doc,
    defaults: {
      models: { roles: { explore: "inherit", title: "inherit", browser: "inherit" } },
      tools: { browser: { enabled: true } },
    },
    effective: {
      models: { roles: { explore: "inherit", title: "inherit", browser: "inherit" } },
      tools: { browser: { enabled: true } },
    },
    inherited: {
      models: { roles: { explore: "inherit", title: "inherit", browser: "inherit" } },
      tools: { browser: { enabled: true } },
    },
    fields: [
      {
        tab: "Models",
        path: ["models", "roles", "explore"],
        label: "Explorer",
        description: "Explore model",
        kind: { type: "text" },
        advanced: false,
      },
      {
        tab: "Models",
        path: ["models", "roles", "browser"],
        label: "Browser",
        description: "Browser subagent model",
        kind: { type: "text" },
        advanced: false,
      },
      {
        tab: "Tools",
        path: ["tools", "browser", "enabled"],
        label: "Enable Browser",
        description: "Enable browser subagent",
        kind: { type: "bool" },
        advanced: false,
      },
    ],
  };
  useSettings.setState({ docs: { global: browserDoc, project: browserDoc }, cwd: "/work" });

  const probe = Promise.withResolvers<unknown>();
  const validation = Promise.withResolvers<unknown>();
  const refresh = Promise.withResolvers<unknown>();
  const savedDocs: Record<string, unknown>[] = [];
  let globalDocument = browserDoc.inherited;
  const callSpy = vi
    .spyOn(rpc, "call")
    .mockImplementation(async (method: string, params?: unknown) => {
      if (method === "browser/probe") {
        return (params as { refresh: boolean }).refresh ? refresh.promise : probe.promise;
      }
      if (method === "browser/test") return validation.promise;
      if (method === "config/get") return { language: "zh" };
      if (method === "config/manage") {
        const action = params as {
          action: string;
          scope: string;
          document?: Record<string, unknown>;
        };
        if (action.action === "read") {
          const inherited = action.scope === "project" ? globalDocument : browserDoc.inherited;
          return { kind: "settings", data: { ...browserDoc, inherited } };
        }
        if (action.action === "save") {
          savedDocs.push(action.document ?? {});
          if (action.scope === "global") globalDocument = action.document ?? {};
          return {
            kind: "settings",
            data: {
              ...browserDoc,
              inherited: action.scope === "project" ? globalDocument : browserDoc.inherited,
              revision: String(savedDocs.length + 1),
              document: action.document ?? {},
              effective: {
                ...(browserDoc.effective as Record<string, unknown>),
                ...(action.document ?? {}),
              },
            },
          };
        }
      }
      return { kind: "updated", data: "" };
    });

  try {
    const view = openDialog();
    const nav = within(view.getByRole("navigation"));

    fireEvent.click(nav.getByRole("button", { name: "Roles" }));
    expect(view.getByText("角色模型与 Fusion 组合")).toBeTruthy();
    expect(view.getByTitle("models.roles.browser")).toBeTruthy();
    expect(view.getByRole("button", { name: "Explorer" }).textContent).toBe("inherit");

    // Browser 专题页内可直接选择 Subagent Model 并写入 models.roles.browser
    fireEvent.click(nav.getByRole("button", { name: "Browser" }));
    const picker = await view.findByRole("button", { name: "Subagent Model" });
    expect(view.queryByText("未检测到可用浏览器")).toBeNull();
    expect(await view.findByText("正在探测可用浏览器…")).toBeTruthy();
    const report = { resolved: null, candidates: [], wsl_mode: "not_wsl", guidance: null };
    probe.resolve(report);
    expect(await view.findByText("未检测到可用浏览器")).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: "Rescan" }));
    expect(callSpy).toHaveBeenCalledWith("browser/probe", { refresh: true });
    expect(view.getByText("未检测到可用浏览器")).toBeTruthy();
    const endpoint = "http://127.0.0.1:9222";
    refresh.resolve({
      ...report,
      candidates: [{ name: "Chrome", path: endpoint, origin: "cdp", usable: true }],
    });
    fireEvent.click(picker);
    const disableItem = await screen.findByRole("option", { name: "Off" });
    expect(screen.getByRole("option", { name: "@Explorer" })).toBeTruthy();
    fireEvent.click(disableItem);

    await waitFor(() => expect(savedDocs).toHaveLength(1));
    expect(savedDocs[0]).toEqual({ models: { roles: { browser: "none" } } });
    expect(picker.textContent).toBe("Off");

    // 校验完成前切换范围：草稿和成功结果都属于发起校验的全局配置。
    const custom = view.getByPlaceholderText<HTMLInputElement>(/Chromium 路径/);
    fireEvent.change(custom, { target: { value: "/opt/browser" } });
    fireEvent.click(view.getByRole("button", { name: "Apply" }));
    fireEvent.click(view.getByRole("button", { name: "Project" }));
    const projectPath = view.getByPlaceholderText<HTMLInputElement>(/Chromium 路径/);
    expect(projectPath.value).toBe("");
    await act(async () => validation.resolve({ ok: true, path: "/opt/browser" }));
    expect(callSpy).toHaveBeenCalledWith(
      "config/manage",
      expect.objectContaining({
        action: "save",
        scope: "global",
        document: expect.objectContaining({ tools: { browser: { executable: "/opt/browser" } } }),
      }),
    );
    expect(projectPath.value).toBe("/opt/browser");
    await act(async () => {
      fireEvent.click(view.getByRole("button", { name: /Auto（自动选择）/ }));
    });
    expect(callSpy).toHaveBeenCalledWith(
      "config/manage",
      expect.objectContaining({
        action: "save",
        scope: "project",
        document: { tools: { browser: { executable: "auto" } } },
      }),
    );
    // 刷新只列出候选；选中后保存 cdp_url，切回 Auto 时不能残留地址。
    fireEvent.click(view.getByRole("button", { name: "Rescan" }));
    const cdp = await view.findByRole("button", { name: /127\.0\.0\.1:9222/ });
    expect(cdp.textContent).toContain("CDP");
    expect(cdp.getAttribute("aria-pressed")).toBe("false");
    await act(async () => fireEvent.click(cdp));
    await waitFor(() =>
      expect(savedDocs.at(-1)).toMatchObject({ tools: { browser: { cdp_url: endpoint } } }),
    );
    expect(cdp.getAttribute("aria-pressed")).toBe("true");
    const auto = view.getByRole("button", { name: /Auto（自动选择）/ });
    expect(auto.getAttribute("aria-pressed")).toBe("false");
    await act(async () => fireEvent.click(auto));
    await waitFor(() =>
      expect(savedDocs.at(-1)).toEqual({ tools: { browser: { executable: "auto" } } }),
    );
  } finally {
    callSpy.mockRestore();
    restore();
  }
});

it("插件页只切换活动标签时也切换项目，旧目录回包不能接管保存", async () => {
  const tabs = useTabs.getState();
  const transcript = useTranscript.getState();
  const session = (id: string) =>
    createView({ id, title: id, cwd: `/${id}`, model: "test", created_at_ms: 0, updated_at_ms: 0 });
  useTranscript.setState({ bySession: { a: session("a"), b: session("b") } });
  useTabs.setState({ open: ["a", "b"], active: "a" });
  useSettings.setState({ scope: "project" });
  const old = Promise.withResolvers<unknown>();
  const pluginDoc: SettingsDocument = {
    ...doc,
    fields: [
      {
        tab: "Plugins",
        path: ["plugins", "enabled"],
        label: "Enable plugins",
        description: "",
        kind: { type: "bool" },
        advanced: false,
      },
    ],
  };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    if (method !== "config/manage") return {};
    const { cwd, scope } = params as { cwd: string; scope: string };
    if (cwd === "/a" && scope === "project") return old.promise;
    return { kind: "settings", data: { ...pluginDoc, path: `${cwd}/${scope}.toml` } };
  });
  try {
    await act(async () => {
      render(<PluginsPage />);
    });
    expect(useSettings.getState().cwd).toBe("/a");
    act(() => useTabs.setState({ active: "b" }));
    expect(useSettings.getState().cwd).toBe("/b");
    await act(async () => {
      old.resolve({ kind: "settings", data: { ...doc, path: "/a/project.toml" } });
    });
    expect(screen.getByTitle("/b/project.toml")).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole("switch", { name: "Enable plugins" }));
    });
    expect(call).toHaveBeenCalledWith(
      "config/manage",
      expect.objectContaining({ action: "save", cwd: "/b", scope: "project" }),
    );
  } finally {
    cleanup();
    call.mockRestore();
    useTabs.setState(tabs);
    useTranscript.setState(transcript);
  }
});

it("重读后仅聚焦过的输入框不回写旧值，实际编辑过的草稿仍可保存", async () => {
  const snapshot = (value: string): SettingsDocument => ({
    ...doc,
    revision: value,
    document: { tools: { text: value } },
    fields: [
      {
        path: ["tools", "text"],
        tab: "Tools",
        label: "Text",
        description: "",
        kind: { type: "text" },
        advanced: false,
      },
    ],
  });
  useSettings.setState({ cwd: "/work", docs: { global: snapshot("old") } });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ kind: "settings", data: snapshot("new") });
  try {
    const view = openDialog();
    fireEvent.click(within(view.getByRole("navigation")).getByRole("button", { name: "Tools" }));
    const input = view.getByLabelText<HTMLInputElement>("Text");
    fireEvent.focus(input);
    await act(() => settingsStore.loadSettings("/work"));
    fireEvent.blur(input);
    expect(call).not.toHaveBeenCalledWith(
      "config/manage",
      expect.objectContaining({ action: "save" }),
    );
    expect(input.value).toBe("new");
    fireEvent.focus(input);
    fireEvent.change(input, { target: { value: "draft" } });
    call.mockResolvedValue({ kind: "settings", data: snapshot("latest") });
    await act(() => settingsStore.loadSettings("/work"));
    expect(input.value).toBe("draft");
    await act(async () => {
      fireEvent.blur(input);
    });
    expect(call).toHaveBeenCalledWith(
      "config/manage",
      expect.objectContaining({
        action: "save",
        revision: "latest",
        document: { tools: { text: "draft" } },
      }),
    );
  } finally {
    call.mockRestore();
  }
});

it("项目配置未就绪时仍能切换范围和搜索，不闪现离线或空结果", async () => {
  useSettings.setState({ docs: { global: doc }, loading: { project: true } });
  const view = openDialog();
  fireEvent.click(within(view.getByRole("navigation")).getByRole("button", { name: "Tools" }));
  fireEvent.click(view.getByRole("button", { name: "Project" }));
  expect(view.queryByText("Offline")).toBeNull();
  expect(view.queryByText("Loading…")).toBeNull();
  const search = view.getByPlaceholderText("搜索设置");
  fireEvent.change(search, { target: { value: "unknown-setting" } });
  expect(await view.findByText("Loading…")).toBeTruthy();
  expect(view.queryByText(/没有匹配/)).toBeNull();
  fireEvent.click(view.getByRole("button", { name: "Global" }));
  expect(view.getByText(/没有匹配/)).toBeTruthy();
  expect(view.queryByText("Loading…")).toBeNull();
});
it("全局先到即可编辑，后台重读不清空快照，也不能覆盖保存结果", async () => {
  const project = Promise.withResolvers<unknown>();
  const stale = Promise.withResolvers<unknown>();
  const reply = { kind: "settings", data: doc };
  const call = vi
    .spyOn(rpc, "call")
    .mockResolvedValueOnce(reply)
    .mockReturnValueOnce(project.promise)
    .mockReturnValueOnce(stale.promise)
    .mockResolvedValueOnce(reply)
    .mockResolvedValueOnce({
      kind: "settings",
      data: { ...doc, revision: "2", document: { language: "zh" } },
    })
    .mockResolvedValue(reply);
  try {
    const first = settingsStore.loadSettings("/work");
    await waitFor(() => expect(useSettings.getState().docs.global).toBe(doc));
    expect(useSettings.getState().loading).toEqual({ global: false, project: true });
    project.resolve(reply);
    await first;
    const reload = settingsStore.loadSettings("/work");
    expect(useSettings.getState().docs.global).toBe(doc);
    await writeField(["language"], "zh");
    await waitFor(() => expect(useSettings.getState().docs.global?.revision).toBe("2"));
    stale.resolve(reply);
    await reload;
    expect(useSettings.getState().docs.global?.document).toEqual({ language: "zh" });
  } finally {
    call.mockRestore();
  }
});
it("开关改动 0ms 乐观生效、在途连点合并为单次尾随同步且不被慢回包覆盖", async () => {
  const switchesDoc: SettingsDocument = {
    ...doc,
    revision: "rev-1",
    defaults: { tools: { report: { enabled: false }, bash: { prefer_builtin: false } } },
    inherited: { tools: { report: { enabled: false }, bash: { prefer_builtin: false } } },
    effective: { tools: { report: { enabled: false }, bash: { prefer_builtin: false } } },
    fields: [
      {
        tab: "Tools",
        path: ["tools", "report", "enabled"],
        label: "Enable report",
        description: "Collect tool reports",
        kind: { type: "bool" },
        advanced: false,
      },
      {
        tab: "Tools",
        path: ["tools", "bash", "prefer_builtin"],
        label: "Prefer builtin",
        description: "Prefer builtin tools",
        kind: { type: "bool" },
        advanced: false,
      },
    ],
  };
  useSettings.setState({ docs: { global: switchesDoc }, cwd: "/work" });

  const calls: {
    revision: string;
    document: Record<string, unknown>;
    deferred: PromiseWithResolvers<unknown>;
  }[] = [];
  const callSpy = vi.spyOn(rpc, "call").mockImplementation((method, params) => {
    if (method === "config/manage") {
      const action = params as {
        action: string;
        revision?: string;
        document?: Record<string, unknown>;
      };
      if (action.action === "save") {
        const deferred = Promise.withResolvers<unknown>();
        calls.push({
          revision: action.revision ?? "",
          document: structuredClone(action.document ?? {}),
          deferred,
        });
        return deferred.promise;
      }
    }
    return Promise.resolve({ kind: "updated", data: "" });
  });

  try {
    const view = openDialog();
    fireEvent.click(within(view.getByRole("navigation")).getByRole("button", { name: "Tools" }));
    const reportSwitch = view.getByRole("switch", { name: "Enable report" });
    const builtinSwitch = view.getByRole("switch", { name: "Prefer builtin" });

    // 点击第一个开关：RPC 尚未返回，UI 立即生效，只发 1 个在途请求
    fireEvent.click(reportSwitch);
    expect(reportSwitch.getAttribute("aria-checked")).toBe("true");
    expect(calls).toHaveLength(1);

    // RPC #1 仍在飞行时连续改第二个开关再翻转两次：全部 0ms 生效，不新发并发请求
    fireEvent.click(builtinSwitch);
    expect(builtinSwitch.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(reportSwitch);
    expect(reportSwitch.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(reportSwitch);
    expect(reportSwitch.getAttribute("aria-checked")).toBe("true");
    expect(calls).toHaveLength(1);

    // 慢回包 #1 仅包含第一次改动，返回后不得把仍在领先的第二个开关回弹成 false
    await act(async () => {
      calls[0].deferred.resolve({
        kind: "settings",
        data: {
          ...switchesDoc,
          revision: "rev-2",
          document: calls[0].document,
          effective: {
            tools: { report: { enabled: true }, bash: { prefer_builtin: false } },
          },
        },
      });
    });
    expect(builtinSwitch.getAttribute("aria-checked")).toBe("true");

    // 立即冲刷：把期间所有连点合并为第 2 次保存，携带最新 revision="rev-2" 与最终状态
    flushSettings();
    await waitFor(() => expect(calls).toHaveLength(2));
    expect(calls[1].revision).toBe("rev-2");
    expect(calls[1].document).toEqual({
      tools: { report: { enabled: true }, bash: { prefer_builtin: true } },
    });

    calls[1].deferred.resolve({
      kind: "settings",
      data: {
        ...switchesDoc,
        revision: "rev-3",
        document: calls[1].document,
        effective: calls[1].document,
      },
    });
    await waitFor(() => expect(useSettings.getState().saving).toBe(0));
  } finally {
    callSpy.mockRestore();
  }
});

it("后台同步失败时自动回滚，且切换目录不会跨项目串写", async () => {
  const projADoc: SettingsDocument = {
    ...doc,
    path: "/proj-a/.moc/config.toml",
    revision: "a-1",
    document: {},
    effective: { tools: { report: { enabled: false } } },
    inherited: { tools: { report: { enabled: false } } },
  };
  const projBDoc: SettingsDocument = {
    ...doc,
    path: "/proj-b/.moc/config.toml",
    revision: "b-1",
    document: { git: { co_author: true } },
    effective: { git: { co_author: true } },
    inherited: {},
  };

  useSettings.setState({ cwd: "/proj-a", scope: "project", docs: { project: projADoc } });

  const saveDeferred = Promise.withResolvers<unknown>();
  const savedCwds: string[] = [];
  const callSpy = vi.spyOn(rpc, "call").mockImplementation((method, params) => {
    if (method === "config/manage") {
      const action = params as { action: string; cwd?: string };
      if (action.action === "save") {
        savedCwds.push(action.cwd ?? "");
        return saveDeferred.promise;
      }
      if (action.action === "read") {
        return Promise.resolve({ kind: "settings", data: projADoc });
      }
    }
    return Promise.resolve({ kind: "updated", data: "" });
  });

  try {
    void writeField(["tools", "report", "enabled"], true, "project");
    expect(useSettings.getState().docs.project?.document).toEqual({
      tools: { report: { enabled: true } },
    });
    expect(savedCwds).toEqual(["/proj-a"]);

    // 在途期间切换到另一个项目目录
    useSettings.setState({ cwd: "/proj-b", docs: { project: projBDoc } });

    // 旧项目保存失败并重读，不得覆盖当前 /proj-b 的文档
    saveDeferred.reject(new Error("boom"));
    await waitFor(() => expect(useSettings.getState().saving).toBe(0));
    expect(useSettings.getState().docs.project).toEqual(projBDoc);

    // 同目录保存失败时回滚到已确认快照
    useSettings.setState({ cwd: "/proj-a", scope: "project", docs: { project: projADoc } });
    const failDeferred = Promise.withResolvers<unknown>();
    callSpy.mockImplementation((method, params) => {
      if (method === "config/manage") {
        const action = params as { action: string };
        if (action.action === "save") return failDeferred.promise;
        if (action.action === "read") return Promise.resolve({ kind: "settings", data: projADoc });
      }
      return Promise.resolve({ kind: "updated", data: "" });
    });
    void writeField(["tools", "report", "enabled"], true, "project");
    expect(useSettings.getState().docs.project?.document).toEqual({
      tools: { report: { enabled: true } },
    });
    failDeferred.reject(new Error("invalid"));
    await waitFor(() => expect(useSettings.getState().saving).toBe(0));
    expect(useSettings.getState().docs.project?.document).toEqual({});
  } finally {
    callSpy.mockRestore();
  }
});

it("模型详情支持原地重命名现有模型 ID 并同步重写 roles 与 fusion 引用", async () => {
  const initialDoc = {
    providers: {
      acme: {
        api: "openai_responses",
        base_url: "https://acme.example/v1",
        models: {
          "gpt-5": { context_window: 400_000 },
        },
      },
    },
    models: {
      roles: { default: "acme/gpt-5:high" },
      fusion: { lead: "acme/gpt-5" },
    },
  };
  const savedDocs: Record<string, unknown>[] = [];
  const callSpy = vi.spyOn(rpc, "call").mockImplementation(async (_method, params) => {
    const action = params as { action: string; document?: Record<string, unknown> };
    if (action.action === "save" && action.document) {
      savedDocs.push(action.document);
      return {
        kind: "settings",
        data: { ...doc, document: action.document, effective: action.document, revision: "2" },
      };
    }
    return { kind: "settings", data: doc };
  });
  try {
    useSettings.setState({
      docs: { global: { ...doc, document: initialDoc, effective: initialDoc } },
    });
    const view = openDialog();
    fireEvent.click(
      within(view.getByRole("navigation")).getByRole("button", { name: "Providers" }),
    );
    fireEvent.click(await view.findByRole("button", { name: /gpt-5/ }));
    expect(view.getByRole("heading", { name: "gpt-5" })).toBeTruthy();

    fireEvent.click(view.getByRole("button", { name: "Rename model" }));
    const input = view.getByRole("textbox", { name: "Rename model" }) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "gpt-5.4" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() => expect(view.getByRole("heading", { name: "gpt-5.4" })).toBeTruthy());
    expect(savedDocs[0]).toEqual({
      providers: {
        acme: {
          api: "openai_responses",
          base_url: "https://acme.example/v1",
          models: {
            "gpt-5.4": { context_window: 400_000 },
          },
        },
      },
      models: {
        roles: { default: "acme/gpt-5.4:high" },
        fusion: { lead: "acme/gpt-5.4" },
      },
    });
  } finally {
    callSpy.mockRestore();
  }
});

it("高级选项在按钮正下方原地展开，Advanced 分区直接展示，搜索命中本地应用设置", () => {
  const prevScrollIntoView = Object.getOwnPropertyDescriptor(
    HTMLElement.prototype,
    "scrollIntoView",
  );
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", {
    configurable: true,
    value: vi.fn(),
  });
  try {
    const richDoc: SettingsDocument = {
      ...doc,
      defaults: { tools: { bash: { timeout_secs: 60 } }, debug: { trace: false } },
      effective: { tools: { bash: { timeout_secs: 60 } }, debug: { trace: false } },
      inherited: { tools: { bash: { timeout_secs: 60 } }, debug: { trace: false } },
      fields: [
        {
          tab: "Tools",
          path: ["tools", "bash", "timeout_secs"],
          label: "Bash timeout",
          description: "Basic timeout",
          kind: { type: "integer" },
          advanced: false,
        },
        {
          tab: "Tools",
          path: ["tools", "bash", "max_output_bytes"],
          label: "Max output bytes",
          description: "Advanced output cap",
          kind: { type: "integer" },
          advanced: true,
        },
        {
          tab: "Advanced",
          path: ["debug", "trace"],
          label: "Trace mode",
          description: "Enable trace logs",
          kind: { type: "bool" },
          advanced: true,
        },
      ],
    };
    useSettings.setState({ docs: { global: richDoc } });
    const view = openDialog();
    const nav = within(view.getByRole("navigation"));

    // Tools 页：点击 Advanced 按钮后，高级项直接展开在按钮下方（DOM 顺序在按钮之后）
    fireEvent.click(nav.getByRole("button", { name: "Tools" }));
    expect(view.queryByText("Max output bytes")).toBeNull();
    const advBtn = view.getByRole("button", { name: /Advanced \(1\)/ });
    fireEvent.click(advBtn);
    const advField = view.getByText("Max output bytes");
    expect(
      advBtn.compareDocumentPosition(advField) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // Extensions > Advanced 分区直接渲染高级字段，无需二次展开
    fireEvent.click(nav.getByRole("button", { name: "Advanced" }));
    expect(view.getByText("Trace mode")).toBeTruthy();

    // 全局搜索可命中本地 App 设置
    fireEvent.change(view.getByPlaceholderText("搜索设置"), { target: { value: "thinking" } });
    expect(view.getByText("Thinking Detail")).toBeTruthy();
  } finally {
    if (prevScrollIntoView)
      Object.defineProperty(HTMLElement.prototype, "scrollIntoView", prevScrollIntoView);
    else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
  }
});

it("移动端与触屏打开设置时不自动聚焦搜索框，且可通过全部分区目录直达任意分区", async () => {
  const prevMatchMedia = window.matchMedia;
  window.matchMedia = vi.fn().mockImplementation((query: string) => ({
    matches: query === "(pointer: coarse)" || query.includes("max-width"),
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  }));
  try {
    const view = openDialog();
    const searchInput = view.getByPlaceholderText("搜索设置");
    expect(document.activeElement).not.toBe(searchInput);

    const nav = view.getByRole("navigation");
    const scroller = nav.querySelector(".overflow-x-auto");
    expect(scroller?.className).toContain("overflow-y-hidden");
    expect(scroller?.className).toContain("touch-pan-x");

    fireEvent.click(within(nav).getByRole("button", { name: "全部分区" }));
    const popover = document.querySelector('[data-slot="popover-content"]') as HTMLElement;
    expect(popover).not.toBeNull();
    fireEvent.click(within(popover).getByRole("button", { name: "Keybindings" }));
    expect(view.getByRole("heading", { name: "Keybindings" })).toBeTruthy();
  } finally {
    window.matchMedia = prevMatchMedia;
  }
});
