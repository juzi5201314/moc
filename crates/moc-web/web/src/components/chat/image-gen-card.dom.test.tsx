import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { parseImageGenResult, toolHeadline } from "@/lib/tool-view";
import type { ToolBlock } from "@/lib/transcript-model";
import { PLAYGROUND_DRAFT_ID, useImagePlayground } from "@/store/image-playground";
import { ImageGenCard } from "./image-gen-card";

const initialLocale = useI18n.getState().locale;
const originalFetch = globalThis.fetch;
const originalCreateObjectURL = URL.createObjectURL;
const originalRevokeObjectURL = URL.revokeObjectURL;

beforeEach(() => {
  useI18n.setState({ locale: "zh" });
  window.history.pushState(null, "", "/");
  URL.createObjectURL = vi.fn(() => "blob:mock-preview");
  URL.revokeObjectURL = vi.fn();
});

afterEach(() => {
  cleanup();
  useI18n.setState({ locale: initialLocale });
  globalThis.fetch = originalFetch;
  URL.createObjectURL = originalCreateObjectURL;
  URL.revokeObjectURL = originalRevokeObjectURL;
  useImagePlayground.setState({ drafts: {}, activeSessionId: null, selectedModel: "" });
});

const sampleResult = [
  "Generated 1 image (openai/gpt-image-1, generate):",
  "- assets/hero.png (1536x1024, image/png, 412.3 KiB)",
  "  revised_prompt: Minimal ceramic mug on warm oak desk",
  "The generated image is already displayed to the user; do not repeat it as a Markdown image unless embedding it in a file.",
].join("\n");

function imageGenTool(overrides: Partial<ToolBlock> = {}): ToolBlock {
  return {
    kind: "tool",
    id: "ig-1",
    toolCallId: "ig-1",
    name: "image_gen",
    arguments: JSON.stringify({ prompt: "minimal coffee mug", output_path: "assets/hero.png" }),
    status: "completed",
    result: sampleResult,
    isError: false,
    images: [],
    children: [],
    awaitingPermission: false,
    ...overrides,
  };
}

it("解析 image_gen 结果与标题并支持展开修订提示词", () => {
  const parsed = parseImageGenResult(sampleResult);
  expect(parsed).toEqual({
    model: "openai/gpt-image-1",
    mode: "generate",
    images: [
      {
        target: "assets/hero.png",
        dimensions: "1536×1024",
        mimeType: "image/png",
        size: "412.3 KiB",
        revisedPrompt: "Minimal ceramic mug on warm oak desk",
      },
    ],
  });

  expect(toolHeadline(imageGenTool())).toEqual({
    verb: "Generated",
    target: "minimal coffee mug",
    scope: "assets/hero.png",
    stat: "1 image",
  });

  const { getByText, queryByText } = render(
    <TooltipProvider>
      <ImageGenCard tool={imageGenTool()} parsed={parsed} level="brief" />
    </TooltipProvider>,
  );
  expect(getByText("assets/hero.png")).toBeTruthy();
  expect(queryByText("Minimal ceramic mug on warm oak desk")).toBeNull();
  fireEvent.click(getByText("Prompt"));
  expect(getByText("Minimal ceramic mug on warm oak desk")).toBeTruthy();
});

it("点击 Playground 按钮可将生成图与提示词送入 Image Playground 草稿并跳转", async () => {
  const blob = new Blob([new Uint8Array([137, 80, 78, 71])], { type: "image/png" });
  globalThis.fetch = vi.fn().mockResolvedValue(new Response(blob, { status: 200 })) as typeof fetch;

  const parsed = parseImageGenResult(sampleResult);
  const { getByRole } = render(
    <TooltipProvider>
      <ImageGenCard tool={imageGenTool()} parsed={parsed} level="brief" />
    </TooltipProvider>,
  );

  fireEvent.click(getByRole("button", { name: /Playground/i }));

  await waitFor(() => {
    expect(window.location.pathname).toBe("/image-playground");
  });
  const pg = useImagePlayground.getState();
  expect(pg.view).toBe("generate");
  expect(pg.activeSessionId).toBeNull();
  expect(pg.selectedModel).toBe("openai/gpt-image-1");
  expect(pg.drafts[PLAYGROUND_DRAFT_ID]?.prompt).toBe("Minimal ceramic mug on warm oak desk");
  expect(pg.drafts[PLAYGROUND_DRAFT_ID]?.uploads).toHaveLength(1);
  expect(pg.drafts[PLAYGROUND_DRAFT_ID]?.uploads[0]?.file.name).toBe("hero.png");
});
