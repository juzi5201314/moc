import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import type { ModelInfo } from "@/protocol/types";
import { useUi } from "@/store/ui";

const state = vi.hoisted(() => ({
  models: [] as ModelInfo[],
  recent: [] as string[],
  pinned: [] as string[],
  levels: {} as Record<string, string>,
  selector: "provider/first",
}));

vi.mock("@/store/connection", () => ({
  useConnection: (select: (value: unknown) => unknown) =>
    select({
      config: {
        models: state.models,
        recent_models: state.recent,
        pinned_models: state.pinned,
        model_levels: state.levels,
        default_model: state.selector,
      },
    }),
  selectModels: (value: { config: { models: ModelInfo[] } }) => value.config.models,
  selectRecentModels: (value: { config: { recent_models: string[] } }) =>
    value.config.recent_models,
  selectPinnedModels: (value: { config: { pinned_models: string[] } }) =>
    value.config.pinned_models,
  setModelPinned: vi.fn(async (id: string, pinned: boolean) => {
    state.pinned = pinned ? [id, ...state.pinned] : state.pinned.filter((item) => item !== id);
    if (pinned)
      state.recent = state.recent.filter((item) => !item.startsWith(`${id}:`) && item !== id);
  }),
  selectModelLevels: (value: { config: { model_levels: Record<string, string> } }) =>
    value.config.model_levels,
}));

vi.mock("@/store/lifecycle", () => ({
  setSessionModel: vi.fn(() => Promise.resolve()),
  setSessionFastMode: vi.fn(() => Promise.resolve()),
}));

import { setModelPinned } from "@/store/connection";
import { ModelPicker, PickerPanel, RoleModelPicker } from "./model-select-popover";

const initialUi = useUi.getState();
const initialLocale = useI18n.getState().locale;
const scrollIntoView = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");

beforeEach(() => {
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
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
  useI18n.setState({ locale: "zh" });
  useUi.setState({ modelPicker: "mobile-picker" });
  state.models = [{ id: "provider/first", display_name: "First", thinking_levels: [] }];
  state.recent = [];
  state.pinned = [];
  vi.clearAllMocks();
  state.levels = {};
  state.selector = "provider/first";
});

afterEach(() => {
  cleanup();
  useUi.setState(initialUi);
  useI18n.setState({ locale: initialLocale });
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  if (scrollIntoView)
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", scrollIntoView);
  else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
});

it("最近使用置顶；详情卡是独立浮层，不在列表弹层里留下遮挡区", async () => {
  state.recent = ["provider/first:high"];
  state.models[0].thinking_levels = ["low", "high"];
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  expect((await view.findAllByRole("option"))[0].textContent).toContain("high");
  await waitFor(() => expect(view.getAllByRole("dialog", { hidden: true })).toHaveLength(2));
  const [list, detail] = view.getAllByRole("dialog", { hidden: true });
  expect(list.className).toContain("max-w-[calc(100vw-2rem)]");
  expect(list.contains(detail)).toBe(false);
  expect(detail.textContent).toContain("first");
});

it("Fusion 对照两侧能力与单价，失效组合不能直接应用", async () => {
  state.selector = "fusion:provider/first:off+local/second:8b:high";
  state.models = [
    {
      id: "provider/first",
      display_name: "First",
      context_window: 128000,
      thinking_levels: ["high", "off"],
      pricing: { input: 2, output: 10 },
      fast_mode: true,
    },
    {
      id: "local/second:8b",
      display_name: "Second",
      thinking_levels: ["off", "high"],
      inputs: ["image"],
      pricing: { input: 0.2, output: 1 },
    },
  ];
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  expect(view.container.querySelector("button")?.textContent).toBe("Fusion");
  const detail = within(view.getAllByRole("dialog")[1]);
  expect(detail.getByText(/in \$2 · out \$10/)).toBeTruthy();
  expect(detail.getByText(/in \$0.2 · out \$1/)).toBeTruthy();
  expect(detail.getByRole("switch", { name: "Lead Fast Mode" })).toBeTruthy();
  expect(detail.getByRole("combobox", { name: "Sidekick" }).textContent).toContain("second:8b");
  const apply = detail.getByRole("button", { name: "Apply" });
  // 将 Sidekick 改为 off，使草稿有别于当前组合，再校验 Lead 的可用等级。
  fireEvent.keyDown(detail.getByRole("combobox", { name: "Sidekick Effort" }), { key: "Enter" });
  fireEvent.click(await view.findByRole("option", { name: "off" }));
  expect(apply.hasAttribute("disabled")).toBe(false);
  state.models = [{ ...state.models[0], thinking_levels: ["high"] }, state.models[1]];
  view.rerender(<ModelPicker sessionId="mobile-picker" />);
  expect(apply.hasAttribute("disabled")).toBe(true);
  state.models = [{ ...state.models[0], thinking_levels: ["high", "off"] }];
  view.rerender(<ModelPicker sessionId="mobile-picker" />);
  expect(detail.getByText(/思考等级不可用/)).toBeTruthy();
  expect(apply.hasAttribute("disabled")).toBe(true);
});
it("空模型列表仍显示搜索和模型管理入口", () => {
  state.models = [];
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  expect(view.getByRole("combobox")).toBeTruthy();
  expect(view.getByRole("button", { name: /Manage providers/ })).toBeTruthy();
  expect(view.queryByRole("option", { name: "first" })).toBeNull();
});

it("搜索无结果后可恢复模型列表", async () => {
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  const search = view.getByRole("combobox");
  fireEvent.change(search, { target: { value: "not-a-model" } });
  await waitFor(() => expect(view.queryByRole("option", { name: "first" })).toBeNull());
  fireEvent.change(search, { target: { value: "" } });
  await waitFor(() => expect(view.getByRole("option", { name: "first" })).toBeTruthy());
});

it("RoleModelPicker 支持角色特殊项、隐藏 Fusion 且 preferOff 选中最近模型不带思考等级", () => {
  state.models = [
    { id: "provider/first", display_name: "First", thinking_levels: ["low", "high"] },
  ];
  state.recent = ["provider/first:high", "fusion:provider/first:high+provider/first:low"];
  const onChange = vi.fn();
  const view = render(
    <RoleModelPicker
      value="inherit"
      displayLabel="沿用主模型"
      specials={[
        { value: "inherit", label: "沿用主模型" },
        { value: "local", label: "本地规则" },
      ]}
      preferOff
      ariaLabel="Session Title"
      onChange={onChange}
    />,
  );
  fireEvent.click(view.getByRole("button", { name: "Session Title" }));
  expect(view.queryByRole("option", { name: /Fusion/ })).toBeNull();
  const options = view.getAllByRole("option");
  expect(options[0].textContent).toContain("沿用主模型");
  expect(options[1].textContent).toContain("本地规则");
  // 最近使用条目去掉会话的 :high 后缀，按标题模型的默认等级生成。
  fireEvent.click(options[2]);
  expect(onChange).toHaveBeenCalledWith("provider/first");
});

it("标题角色只在模型支持时默认选择 off", () => {
  const props = { selector: "provider/first", preferOff: true, onPick: vi.fn(), onClose: vi.fn() };
  state.models = [
    { id: "provider/first", display_name: "First", thinking_levels: ["high", "low"] },
  ];
  const view = render(<PickerPanel {...props} />);
  const effort = () => view.getByRole("combobox", { name: "Effort" });
  expect(effort().textContent).toBe("high");
  state.models = [{ ...state.models[0], thinking_levels: ["high", "off"] }];
  view.rerender(<PickerPanel {...props} />);
  expect(effort().textContent).toBe("off");
});

it("RoleModelPicker 已配置 low 时在 Recent 中保留 low，点选不会覆盖回 off", () => {
  state.models = [
    { id: "provider/first", display_name: "First", thinking_levels: ["off", "low", "high"] },
  ];
  state.recent = ["provider/first:max"];
  state.levels = { "provider/first": "max" };
  const onChange = vi.fn();
  const view = render(
    <RoleModelPicker
      value="provider/first:low"
      displayLabel="first"
      displayLevel="low"
      specials={[{ value: "inherit", label: "沿用主模型" }]}
      preferOff
      ariaLabel="Session Title"
      onChange={onChange}
    />,
  );
  fireEvent.click(view.getByRole("button", { name: "Session Title" }));
  const options = view.getAllByRole("option");
  // options[0] 为特殊项 inherit，options[1] 为 Recent 中的 provider/first
  expect(options[1].textContent).toContain("low");
  fireEvent.click(options[1]);
  expect(onChange).not.toHaveBeenCalled();
  // 非 preferOff 角色：Recent 条目显示角色自身当前等级，而不是会话 recent 的旧等级。
  view.rerender(
    <RoleModelPicker
      value="provider/first:low"
      displayLabel="first"
      displayLevel="low"
      ariaLabel="Explore"
      onChange={onChange}
    />,
  );
  fireEvent.click(view.getByRole("button", { name: "Explore" }));
  expect(view.getAllByRole("option")[0].textContent).toContain("low");
});

it("ModelPicker 在供应商列表与搜索结果中优先使用按模型记忆的思考等级而非当前会话等级", async () => {
  const { setSessionModel } = await import("@/store/lifecycle");
  state.models = [
    {
      id: "provider/current",
      display_name: "Current",
      thinking_levels: ["off", "low", "high", "xhigh"],
    },
    {
      id: "provider/remembered",
      display_name: "Remembered",
      thinking_levels: ["off", "low", "high", "xhigh"],
    },
  ];
  state.recent = ["provider/current:xhigh"];
  state.levels = { "provider/current": "xhigh", "provider/remembered": "high" };
  state.selector = "provider/current:xhigh";
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  // 搜索会隐藏 Recent 分组，确保命中供应商列表条目。
  fireEvent.change(view.getByPlaceholderText(/搜索模型|model/i), {
    target: { value: "remembered" },
  });
  const option = await waitFor(() => view.getByRole("option", { name: /remembered/i }));
  fireEvent.click(option);
  expect(setSessionModel).toHaveBeenCalledWith("mobile-picker", "provider/remembered:high");
});

it("详情卡固定不切换模型或关窗，Recent 移入 Pinned 后保持详情和按钮焦点", async () => {
  const { setSessionModel } = await import("@/store/lifecycle");
  state.models = [
    { id: "provider/first", display_name: "First", thinking_levels: ["off", "high"] },
    { id: "provider/second", display_name: "Second", thinking_levels: ["off", "high"] },
  ];
  state.recent = ["provider/first:high", "provider/second:off"];
  state.levels = { "provider/first": "high" };
  state.selector = "provider/first:high";
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  // 方向键高亮 Recent，覆盖条目在固定后从分组中卸载的情况。
  fireEvent.keyDown(view.getByPlaceholderText(/搜索模型|model/i), { key: "Home" });
  const pin = view.getByRole("button", { name: "Pin" });
  pin.focus();
  fireEvent.click(pin);
  await waitFor(() => expect(pin.getAttribute("aria-pressed")).toBe("true"));
  expect(setModelPinned).toHaveBeenCalledWith("provider/first", true);
  expect(setSessionModel).not.toHaveBeenCalled();
  // jsdom 没有布局，hideWhenDetached 会隐藏浮层；仍应保持挂载、打开和焦点。
  const dialogs = view.getAllByRole("dialog", { hidden: true });
  expect(dialogs).toHaveLength(2);
  expect(dialogs.every((node) => node.getAttribute("data-state") === "open")).toBe(true);
  expect(document.activeElement).toBe(pin);
  const groups = view.getAllByRole("group");
  expect(groups[0]).toBe(view.getByRole("group", { name: "Pinned" }));
  expect(groups[0].textContent).toContain("first high");
  expect(groups[1]).toBe(view.getByRole("group", { name: "Recent" }));
  expect(groups[1].textContent).not.toContain("first");
  fireEvent.click(pin);
  await waitFor(() => expect(pin.getAttribute("aria-pressed")).toBe("false"));
  expect(setModelPinned).toHaveBeenLastCalledWith("provider/first", false);
  expect(document.activeElement).toBe(pin);
  expect(setSessionModel).not.toHaveBeenCalled();
});

it("搜索固定模型只显示一次且保留固定标记，选择沿用记忆等级", async () => {
  const { setSessionModel } = await import("@/store/lifecycle");
  state.models = [
    { id: "provider/first", display_name: "First", thinking_levels: ["off", "low", "high"] },
    { id: "provider/second", display_name: "Second", thinking_levels: ["off", "low", "high"] },
  ];
  state.pinned = ["provider/second"];
  state.levels = { "provider/second": "high" };
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  fireEvent.change(view.getByPlaceholderText(/搜索模型|model/i), { target: { value: "second" } });
  await waitFor(() => expect(view.getAllByRole("option")).toHaveLength(1));
  const option = view.getByRole("option");
  expect(within(option).getByLabelText("Pinned")).toBeTruthy();
  fireEvent.click(option);
  expect(setSessionModel).toHaveBeenCalledWith("mobile-picker", "provider/second:high");
});

it("固定保存失败保持原分组，进行中的重复操作只提交一次", async () => {
  const { toast } = await import("sonner");
  const error = vi.spyOn(toast, "error");
  let rejectSave!: (error: Error) => void;
  vi.mocked(setModelPinned).mockImplementationOnce(
    () =>
      new Promise<void>((_, reject) => {
        rejectSave = reject;
      }),
  );
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  const pin = view.getByRole("button", { name: "Pin" });
  fireEvent.click(pin);
  fireEvent.click(pin);
  expect(setModelPinned).toHaveBeenCalledTimes(1);
  rejectSave(new Error("保存失败"));
  await waitFor(() => expect(error).toHaveBeenCalled());
  expect(pin.getAttribute("aria-pressed")).toBe("false");
  expect(pin.getAttribute("aria-disabled")).toBe("false");
  expect(view.queryByText("Pinned")).toBeNull();
});

it("只读 PickerPanel 继承记忆等级但不暴露 Pin/管理入口，选等级仅影响本次回传", async () => {
  const { setSessionModel } = await import("@/store/lifecycle");
  state.models = [
    { id: "provider/first", display_name: "First", thinking_levels: ["off", "low", "high"] },
    { id: "provider/second", display_name: "Second", thinking_levels: ["off", "low", "high"] },
  ];
  state.pinned = ["provider/first"];
  state.recent = ["provider/first:high"];
  state.levels = { "provider/first": "high", "provider/second": "low" };
  const onPick = vi.fn();
  const onClose = vi.fn();
  const view = render(
    <PickerPanel
      selector=""
      initialSearch="second"
      readOnly
      allowFusion={false}
      showManage={false}
      onPick={onPick}
      onClose={onClose}
    />,
  );
  // 只读模式隐藏 Pin 与 Manage providers，且初始过滤词立即生效。
  expect(view.queryByRole("button", { name: "Pin" })).toBeNull();
  expect(view.queryByRole("button", { name: "Unpin" })).toBeNull();
  expect(view.queryByText(/Manage providers/i)).toBeNull();
  const option = await waitFor(() => view.getByRole("option", { name: /second/i }));
  // 在侧卡改思考等级不会立即触发 onPick 或写回记忆（jsdom 下 hideWhenDetached 置 visibility: hidden）。
  const levelBtn = document.body.querySelector<HTMLButtonElement>('button[aria-label="Effort"]');
  if (!levelBtn) throw new Error("未找到 Effort 选择器");
  expect(levelBtn.textContent).toBe("low");
  levelBtn.hasPointerCapture = () => false;
  levelBtn.setPointerCapture = () => {};
  levelBtn.releasePointerCapture = () => {};
  fireEvent.keyDown(levelBtn, { key: "Enter" });
  const highItem = await waitFor(() => {
    const items = [...document.body.querySelectorAll<HTMLElement>('[data-slot="select-item"]')];
    const match = items.find((item) => item.textContent?.trim() === "high");
    if (!match) throw new Error("未找到 high 选项");
    return match;
  });
  fireEvent.click(highItem);
  expect(onPick).not.toHaveBeenCalled();
  expect(levelBtn.textContent).toBe("high");
  // 确认选中模型时带出本次选择的思考等级，且不修改置顶/记忆/会话。
  fireEvent.click(option);
  expect(onPick).toHaveBeenCalledWith("provider/second:high");
  expect(onClose).toHaveBeenCalled();
  expect(setModelPinned).not.toHaveBeenCalled();
  expect(setSessionModel).not.toHaveBeenCalled();
  expect(state.levels["provider/second"]).toBe("low");
});
