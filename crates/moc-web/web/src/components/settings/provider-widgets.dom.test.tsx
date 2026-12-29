import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { setPath } from "@/lib/settings-doc";
import type { ConfigField, SettingsDocument } from "@/protocol/types";
import { FieldRow } from "./field";
import { RequestParamsEditor } from "./provider-widgets";
import * as settingsStore from "./settings-store";

const initialLocale = useI18n.getState().locale;
const emptyDoc: SettingsDocument = {
  defaults: {},
  document: {},
  effective: {},
  fields: [],
  inherited: {},
  model_template: {},
  provider_template: {},
  path: "config.toml",
  revision: "1",
};

function choice(...values: string[]): ConfigField["kind"] {
  return { type: "choice", options: values.map((value) => ({ value, label: value })) };
}

function param(base: string[], name: string, kind: ConfigField["kind"]): ConfigField {
  return {
    tab: "providers",
    path: [...base, "extra_body", ...name.split(".")],
    label: name,
    description: "",
    kind,
    advanced: true,
  };
}

function contextField(basePath: string[]) {
  return param(basePath, "reasoning.context", choice("auto", "current_turn", "all_turns"));
}

function editor(fields: ConfigField[], doc = emptyDoc, rawFields: ConfigField[] = []) {
  return (
    <TooltipProvider>
      <RequestParamsEditor
        fields={fields}
        rawFields={rawFields}
        doc={doc}
        renderField={(item, paramDefault) => (
          <FieldRow field={item} doc={doc} paramDefault={paramDefault} />
        )}
      />
    </TooltipProvider>
  );
}

function addContext() {
  fireEvent.click(screen.getByRole("button", { name: "Add parameter" }));
  fireEvent.click(screen.getByRole("button", { name: "reasoning.context" }));
}

const removeName = "移除参数 reasoning.context";
const providerPath = ["providers", "acme"];
const modelPath = [...providerPath, "models", "gpt-test", "compat"];

beforeEach(() => {
  useI18n.setState({ locale: "zh" });
});
afterEach(() => {
  cleanup();
  useI18n.setState({ locale: initialLocale });
  vi.restoreAllMocks();
});

it("常用参数按协议常驻，未配置时不写入、不计数，也不出现在添加菜单中", () => {
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const fields = [
    param(modelPath, "store", { type: "optional_bool" }),
    param(modelPath, "reasoning.summary", choice("auto", "concise", "detailed")),
    param(modelPath, "text.verbosity", choice("low", "medium", "high")),
    contextField(modelPath),
  ];
  const raw: ConfigField = {
    ...fields[0],
    path: [...modelPath, "extra_body"],
    label: "extra_body",
    kind: { type: "object" },
  };
  const effective = setPath({}, [...providerPath, "api"], "openai_responses");
  const view = render(editor(fields, { ...emptyDoc, effective }, [raw]));
  expect(screen.getByText("API Request Params · 0/4")).toBeTruthy();
  expect(screen.getAllByRole("group").map((el) => el.getAttribute("aria-label"))).toEqual([
    "text.verbosity",
    "reasoning.summary",
    "store",
  ]);
  expect(screen.queryByRole("button", { name: /Default/ })).toBeNull();
  for (const name of ["medium", "auto", "On"]) {
    const selected = screen.getByRole("button", { name, pressed: true });
    fireEvent.click(selected);
  }
  expect(screen.queryByRole("button", { name: "Reset" })).toBeNull();
  expect(screen.queryByRole("button", { name: /移除参数/ })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Raw JSON" }));
  expect(screen.queryByText("text.verbosity")).toBeNull();
  expect(screen.getByText("extra_body")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Raw JSON" }));
  fireEvent.click(screen.getByRole("button", { name: "Add parameter" }));
  expect(within(screen.getByRole("list")).getAllByRole("button")).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "reasoning.context" }));
  expect(save).not.toHaveBeenCalled();

  const websocket = setPath(effective, [...modelPath.slice(0, 4), "websocket"], true);
  view.rerender(editor(fields, { ...emptyDoc, effective: websocket }));
  expect(screen.getByRole("button", { name: "Off", pressed: true })).toBeTruthy();

  const chat = param(providerPath, "verbosity", choice("low", "medium", "high"));
  const store = param(providerPath, "store", { type: "optional_bool" });
  const chatDoc = { ...emptyDoc, effective: setPath({}, [...providerPath, "api"], "openai_chat") };
  view.rerender(editor([chat, store], chatDoc));
  expect(screen.getByRole("button", { name: "medium", pressed: true })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Off", pressed: true })).toBeTruthy();
  expect(screen.queryByText("reasoning.summary")).toBeNull();
});

it("常驻参数直接选中继承值，重置只清除本层配置", async () => {
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const summary = param(modelPath, "reasoning.summary", choice("auto", "concise", "detailed"));
  const store = param(modelPath, "store", { type: "optional_bool" });
  const fields = [summary, store];
  const effective = setPath({}, [...providerPath, "extra_body"], {
    reasoning: { summary: "detailed" },
    store: true,
  });
  const view = render(editor(fields, { ...emptyDoc, effective }));
  const group = (field: ConfigField) => within(screen.getByRole("group", { name: field.label }));
  expect(group(summary).getByRole("button", { name: "detailed", pressed: true })).toBeTruthy();
  expect(group(store).getByRole("button", { name: "On", pressed: true })).toBeTruthy();
  expect(group(store).getAllByRole("button")).toHaveLength(2);
  fireEvent.click(group(summary).getByRole("button", { name: "auto" }));
  expect(save).toHaveBeenLastCalledWith(summary.path, "auto");
  fireEvent.click(group(store).getByRole("button", { name: "Off" }));
  expect(save).toHaveBeenLastCalledWith(store.path, false);

  const document = setPath(setPath({}, summary.path, "auto"), store.path, false);
  view.rerender(editor(fields, { ...emptyDoc, effective, document }));
  expect(screen.getByText("API Request Params · 2/2")).toBeTruthy();
  expect(group(summary).getByRole("button", { name: "auto", pressed: true })).toBeTruthy();
  expect(group(store).getByRole("button", { name: "Off", pressed: true })).toBeTruthy();
  const resets = screen.getAllByRole("button", { name: "Reset" });
  expect(resets).toHaveLength(2);
  resets.forEach((reset, index) => {
    fireEvent.click(reset);
    expect(save).toHaveBeenLastCalledWith(fields[index].path, undefined, "global");
  });
  view.rerender(editor(fields, { ...emptyDoc, effective }));
  await waitFor(() => expect(screen.queryAllByRole("button", { name: "Reset" })).toHaveLength(0));
  expect(group(summary).getByRole("button", { name: "detailed", pressed: true })).toBeTruthy();
  expect(group(store).getByRole("button", { name: "On", pressed: true })).toBeTruthy();
});

it("新添加但尚未填写的请求参数可以移除并重新添加，无需保存", async () => {
  const field = contextField(modelPath);
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  render(editor([field]));
  addContext();
  fireEvent.click(screen.getByRole("button", { name: removeName }));
  await waitFor(() => expect(screen.queryByText(field.label)).toBeNull());
  expect(save).not.toHaveBeenCalled();
  addContext();
  expect(screen.getByRole("button", { name: removeName })).toBeTruthy();
});

it.each([
  { scope: "供应商", basePath: providerPath },
  { scope: "模型", basePath: modelPath },
])("请求参数删除时清除已保存的值和添加状态：$scope", async ({ basePath }) => {
  const field = contextField(basePath);
  const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
  const view = render(editor([field]));
  addContext();
  fireEvent.click(screen.getByRole("button", { name: "current_turn" }));
  expect(save).toHaveBeenLastCalledWith(field.path, "current_turn");
  const document = setPath({}, field.path, "current_turn");
  view.rerender(editor([field], { ...emptyDoc, document, effective: document }));

  fireEvent.click(screen.getByRole("button", { name: removeName }));
  await waitFor(() => expect(save).toHaveBeenLastCalledWith(field.path, undefined));
  view.rerender(editor([field]));
  await waitFor(() => expect(screen.queryByText(field.label)).toBeNull());
  addContext();
  expect(screen.getByRole("button", { name: removeName })).toBeTruthy();
});

it.each(["inherited", "provider"] as const)(
  "移除请求参数覆盖后继续显示继承值，不提供无效删除操作：%s",
  async (source) => {
    const field = contextField(modelPath);
    const inherited = source === "inherited" ? setPath({}, field.path, "all_turns") : {};
    const effective =
      source === "provider" ? setPath({}, contextField(providerPath).path, "all_turns") : inherited;
    const inheritedDoc = { ...emptyDoc, inherited, effective };
    const save = vi.spyOn(settingsStore, "writeField").mockResolvedValue(true);
    const view = render(editor([field], inheritedDoc));
    expect(screen.getByText(field.label)).toBeTruthy();
    expect(screen.queryByRole("button", { name: removeName })).toBeNull();

    const document = setPath({}, field.path, "current_turn");
    view.rerender(editor([field], { ...inheritedDoc, document }));
    fireEvent.click(screen.getByRole("button", { name: removeName }));
    await waitFor(() => expect(save).toHaveBeenCalledWith(field.path, undefined));
    view.rerender(editor([field], inheritedDoc));
    expect(screen.getByRole("button", { name: "all_turns", pressed: true })).toBeTruthy();
    expect(screen.queryByRole("button", { name: removeName })).toBeNull();
  },
);
