import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { inferModelEntry, modelEntryFromCatalog } from "@/lib/provider-presets";
import { deriveOptimisticDoc, getPath } from "@/lib/settings-doc";
import { rpc } from "@/protocol/client";
import type { ConfigField, SettingsDocument } from "@/protocol/types";
import { ModelEditor } from "./model-editor";
import * as settings from "./settings-store";

const initialSettings = settings.useSettings.getState();
const initialLocale = useI18n.getState().locale;
const id = "vendor/m.1:free";
const path = ["providers", "gateway", "models", id];

beforeEach(() => {
  useI18n.setState({ locale: "en" });
  settings.useSettings.setState({ cwd: "/project", scope: "global", saving: 0 });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  settings.useSettings.setState(initialSettings);
  useI18n.setState({ locale: initialLocale });
});

function editor(api: string, model: Record<string, unknown>, revision = "1") {
  const document = {
    providers: { gateway: { api, decision_dialect: "google", models: { [id]: model } } },
  };
  const field = (key: string, kind: ConfigField["kind"]): ConfigField => ({
    path: [...path, ...key.split(".")],
    tab: "providers",
    label: key,
    description: "",
    kind,
    advanced: false,
  });
  const doc: SettingsDocument = {
    document,
    effective: document,
    revision,
    path: "settings.toml",
    defaults: {},
    inherited: {},
    provider_template: {},
    model_template: { compat: { decision_dialect: "system_one" } },
    fields: [
      field("image_gen", { type: "bool" }),
      field("input", { type: "strings" }),
      field("reasoning", { type: "bool" }),
      field("compat.decision_dialect", {
        type: "choice",
        options: [{ value: "google", label: "Google" }],
      }),
    ],
  };
  return (
    <TooltipProvider>
      <ModelEditor
        doc={deriveOptimisticDoc(doc, document, "global")}
        basePath={path}
        title={id}
        inherited={false}
        siblingIds={[id]}
        onBack={vi.fn()}
        onDeleted={vi.fn()}
      />
    </TooltipProvider>
  );
}

it("混合网关导入决策格式，切换类型只写一次并保留隐藏字段", () => {
  const item = { id, name: id, decision_dialect: "openrouter" as const, input: ["text", "image"] };
  expect(modelEntryFromCatalog(item, "openai_chat")).toEqual({
    decision: true,
    input: item.input,
    compat: { decision_dialect: "openrouter" },
  });
  expect(modelEntryFromCatalog(item, "decisions")).toEqual({ input: item.input });
  expect(inferModelEntry("gpt-image-1", "decisions")).toEqual({});
  const save = vi.spyOn(settings, "writeSettings").mockResolvedValue(true);
  render(editor("openai_chat", { image_gen: true }));
  fireEvent.click(screen.getByRole("button", { name: "Decision" }));
  expect(save).toHaveBeenCalledOnce();
  const updated = save.mock.calls[0][0]({
    providers: { gateway: { models: { [id]: { image_gen: true, reasoning: false } } } },
  });
  expect(getPath(updated, path)).toEqual({ image_gen: false, decision: true, reasoning: false });
});

it("专用模型只测试已保存的内置样例，保存期间禁用并丢弃旧响应", async () => {
  const call = vi.spyOn(rpc, "call");
  const old = Promise.withResolvers<unknown>();
  call.mockReturnValueOnce(old.promise);
  const view = render(editor("decisions", { input: ["text", "image"] }));
  expect(screen.queryByRole("button", { name: "Decision" })).toBeNull();
  expect(screen.queryByText("audio")).toBeNull();
  expect(screen.queryByText("reasoning")).toBeNull();
  expect(screen.getByText("Google")).toBeTruthy();
  expect(call).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Test image" }));
  expect(call).toHaveBeenCalledWith("config/manage", {
    action: "test_decision",
    cwd: "/project",
    provider_id: "gateway",
    model_id: id,
    sample: "image",
  });
  act(() => settings.useSettings.setState({ saving: 1 }));
  expect(screen.getByRole("button", { name: "Test text" }).hasAttribute("disabled")).toBe(true);
  view.rerender(editor("decisions", { input: ["text"] }, "2"));
  act(() => settings.useSettings.setState({ saving: 0 }));
  expect(screen.queryByText("Test image")).toBeNull();
  const reply = {
    kind: "decision_test",
    data: { latency_ms: 10, response: { answers: { safe: { type: "refusal" } } } },
  };
  await act(async () => old.resolve(reply));
  expect(screen.queryByText("Refused")).toBeNull();
  call.mockResolvedValueOnce(reply);
  fireEvent.click(screen.getByRole("button", { name: "Test text" }));
  expect(await screen.findByText("Refused")).toBeTruthy();
});
