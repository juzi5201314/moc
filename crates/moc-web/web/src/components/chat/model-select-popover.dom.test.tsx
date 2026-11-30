import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import type { ModelInfo } from "@/protocol/types";
import { useUi } from "@/store/ui";

const state = vi.hoisted(() => ({
  models: [] as ModelInfo[],
  recent: [] as string[],
  levels: {} as Record<string, string>,
  selector: "provider/first",
}));

vi.mock("@/store/connection", () => ({
  useConnection: (select: (value: unknown) => unknown) =>
    select({
      config: {
        models: state.models,
        recent_models: state.recent,
        model_levels: state.levels,
        default_model: state.selector,
      },
    }),
  selectModels: (value: { config: { models: ModelInfo[] } }) => value.config.models,
  selectRecentModels: (value: { config: { recent_models: string[] } }) =>
    value.config.recent_models,
  selectModelLevels: (value: { config: { model_levels: Record<string, string> } }) =>
    value.config.model_levels,
}));

vi.mock("@/store/lifecycle", () => ({
  setSessionModel: vi.fn(() => Promise.resolve()),
  setSessionFastMode: vi.fn(() => Promise.resolve()),
}));

import { ModelPicker, RoleModelPicker } from "./model-select-popover";

const initialUi = useUi.getState();
const initialLocale = useI18n.getState().locale;
const scrollIntoView = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");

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
  useUi.setState({ modelPicker: "mobile-picker" });
  state.models = [{ id: "provider/first", display_name: "First", thinking_levels: [] }];
  state.recent = [];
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

it("最近使用置顶；详情卡是独立浮层，不在列表弹层里留下遮挡区", () => {
  state.recent = ["provider/first:high"];
  const view = render(<ModelPicker sessionId="mobile-picker" />);
  expect(view.getAllByRole("option")[0].textContent).toContain("high");
  const [list, detail] = view.getAllByRole("dialog");
  expect(list.className).toContain("max-w-[calc(100vw-2rem)]");
  expect(list.contains(detail)).toBe(false);
  expect(detail.textContent).toContain("first");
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
  // 最近使用条目去掉了会话的 :high 后缀，点选后写回裸模型 ID（默认关闭思考）。
  fireEvent.click(options[2]);
  expect(onChange).toHaveBeenCalledWith("provider/first");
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
  fireEvent.change(view.getByPlaceholderText(/model/i), { target: { value: "remembered" } });
  const option = await waitFor(() => view.getByRole("option", { name: /remembered/i }));
  fireEvent.click(option);
  expect(setSessionModel).toHaveBeenCalledWith("mobile-picker", "provider/remembered:high");
});
