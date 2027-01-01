import { fireEvent, render, waitFor } from "@testing-library/react";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { FileImage } from "@/components/common/file-image";
import { createEmptyDocument } from "@/components/sketch/types";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { toInput, useComposer } from "@/store/composer";
import { useSketchModal } from "@/store/sketch";
import * as sketchArtifacts from "@/store/sketch-artifacts";
import { ImagePreviewDialog } from "./image-preview-dialog";

function PreviewHarness({ src }: { src: string }) {
  const [open, setOpen] = useState(true);
  return (
    <ImagePreviewDialog
      open={open}
      src={src}
      alt="Preview"
      title="Image preview"
      onOpenChange={setOpen}
    />
  );
}

function defineSizes(el: HTMLElement, sizes: Record<string, number>) {
  for (const [key, value] of Object.entries(sizes)) {
    Object.defineProperty(el, key, { value, configurable: true });
  }
}

function scaleOf(el: HTMLElement): number {
  return Number(/scale\(([^)]+)\)/.exec(el.getAttribute("style") ?? "")?.[1]);
}

it("zooms with the wheel, clamps at the minimum, and resets when the image changes", () => {
  const view = render(<PreviewHarness src="first.png" />);
  const image = view.getByAltText("Preview");

  // 缩放量与滚动量成比例：100px 一档是 2^0.2，触控板捏合的小增量不会整档跳。
  fireEvent.wheel(image, { deltaY: -100 });
  expect(scaleOf(image)).toBeCloseTo(2 ** 0.2, 6);
  fireEvent.wheel(image, { deltaY: -5, ctrlKey: true });
  expect(scaleOf(image)).toBeCloseTo(2 ** 0.3, 6);

  fireEvent.wheel(image, { deltaY: 100 });
  fireEvent.wheel(image, { deltaY: 100 });
  expect(image.getAttribute("style")).toContain("scale(1)");

  view.rerender(<PreviewHarness src="second.png" />);
  expect(view.getByAltText("Preview").getAttribute("style")).toContain("scale(1)");
});

it("closes on blank backdrop click but stays open when clicking or dragging the image", () => {
  const view = render(<PreviewHarness src="first.png" />);
  const image = view.getByAltText("Preview");
  const stage = image.parentElement as HTMLElement;

  // 直接点击图片不关闭。
  fireEvent.pointerDown(image, { pointerId: 1, button: 0, clientX: 100, clientY: 100 });
  fireEvent.pointerUp(image, { pointerId: 1, button: 0, clientX: 100, clientY: 100 });
  fireEvent.click(image);
  expect(view.queryByAltText("Preview")).not.toBeNull();

  // 在图片上拖拽并模拟松手后 click 落在空白舞台，不应误关预览。
  fireEvent.pointerDown(image, { pointerId: 1, button: 0, clientX: 100, clientY: 100 });
  fireEvent.pointerMove(image, { pointerId: 1, clientX: 140, clientY: 75 });
  fireEvent.pointerUp(image, { pointerId: 1, button: 0, clientX: 140, clientY: 75 });
  fireEvent.click(stage);
  expect(view.queryByAltText("Preview")).not.toBeNull();
  expect(image.getAttribute("style")).toContain("translate3d(40px, -25px, 0)");

  // 点击图片外空白舞台直接关闭预览。
  fireEvent.pointerDown(stage, { pointerId: 2, button: 0, clientX: 10, clientY: 10 });
  fireEvent.click(stage);
  expect(view.queryByAltText("Preview")).toBeNull();
});

it("clamps pan within stage bounds and resets offset on double-click or zoom-out", () => {
  const view = render(<PreviewHarness src="first.png" />);
  const image = view.getByAltText("Preview");
  const stage = image.parentElement as HTMLElement;

  // 小图（400×300）放在 1000×800 舞台里，1x 最大可拖偏移为 (300, 250)。
  defineSizes(stage, { clientWidth: 1000, clientHeight: 800 });
  defineSizes(image, { offsetWidth: 400, offsetHeight: 300 });

  fireEvent.pointerDown(image, { pointerId: 1, button: 0, clientX: 500, clientY: 400 });
  fireEvent.pointerMove(image, { pointerId: 1, clientX: 1000, clientY: 0 });
  fireEvent.pointerUp(image, { pointerId: 1, button: 0, clientX: 1000, clientY: 0 });
  expect(image.getAttribute("style")).toContain("translate3d(300px, -250px, 0) scale(1)");

  // 双击有偏移的图直接复位，再双击放大到 2x。
  fireEvent.doubleClick(image);
  expect(image.getAttribute("style")).toContain("translate3d(0px, 0px, 0) scale(1)");

  fireEvent.doubleClick(image);
  expect(image.getAttribute("style")).toContain("scale(2)");

  // 放大后拖动再滚轮缩回 1x 时，偏移一并归零。
  fireEvent.pointerDown(image, { pointerId: 2, button: 0, clientX: 500, clientY: 400 });
  fireEvent.pointerMove(image, { pointerId: 2, clientX: 560, clientY: 430 });
  fireEvent.pointerUp(image, { pointerId: 2, button: 0, clientX: 560, clientY: 430 });
  expect(image.getAttribute("style")).toContain("translate3d(60px, 30px, 0) scale(2)");

  for (let i = 0; i < 5; i += 1) {
    fireEvent.wheel(stage, { deltaY: 100 });
  }
  expect(image.getAttribute("style")).toContain("translate3d(0px, 0px, 0) scale(1)");
});

it.each([true, false])("侧栏和正文绘图只向来源会话追加（侧栏=%s）", async (selectable) => {
  const sessionId = "image-source";
  const target = { kind: "fs", path: "/repo/shot.png" } as const;
  const save = vi.spyOn(sketchArtifacts, "saveNextSketchVersion").mockResolvedValue({
    uri: "artifact://sketches/sketch-v1.json",
    size: 100,
  });
  const view = render(
    <FileImage target={target} sessionId={sessionId} alt="截图" selectable={selectable} />,
    { wrapper: TooltipProvider },
  );
  try {
    expect(view.getByRole("button", { name: t("ic.comment") })).toBeTruthy();
    const src = view.getByAltText("截图").getAttribute("src");
    if (!selectable) fireEvent.click(view.getByAltText("截图"));
    fireEvent.click(view.getByRole("button", { name: t("sk.annotate") }));
    expect(view.queryByRole("dialog")).toBeNull();
    const sketch = useSketchModal.getState().request;
    expect(sketch).toMatchObject({ sessionId, backgroundImage: { src }, allowReplace: false });
    view.unmount();
    useComposer.getState().setText(sessionId, "保留正文");
    const document = createEmptyDocument();
    document.elements.push({ id: "moc-bg-image", type: "image" }, { id: "a", type: "arrow" });
    await sketch?.onConfirm({
      mode: "append",
      document,
      file: new File(["new"], "drawing.png", { type: "image/png" }),
      dataUrl: "data:image/png;base64,bmV3",
      base64: "bmV3",
      mediaType: "image/png",
    });
    const draft = useComposer.getState().drafts[sessionId];
    expect(draft.text.trim()).toBe("保留正文 #1");
    expect(save).not.toHaveBeenCalled();
    expect(draft.images[0].sketch).toBe(document);
    expect(draft.images[0].sketchUri).toBeUndefined();
    expect(draft.images).toMatchObject([
      { name: "drawing.png", source: { Base64: { data: "bmV3" } } },
    ]);
  } finally {
    save.mockRestore();
    useSketchModal.getState().close();
    useComposer.getState().dropSession(sessionId);
  }
});

function selectRegion(image: HTMLElement) {
  defineSizes(image, { naturalWidth: 1000, naturalHeight: 600 });
  vi.spyOn(image, "getBoundingClientRect").mockReturnValue(new DOMRect(40, 20, 500, 300));
  fireEvent.pointerDown(image, { pointerId: 1, button: 0, clientX: 440, clientY: 230 });
  fireEvent.pointerMove(image, { pointerId: 1, clientX: 140, clientY: 80 });
  fireEvent.pointerUp(image, { pointerId: 1, clientX: -10, clientY: 80 });
  fireEvent.click(image, { detail: 1 });
}

it("文件反向拖选按原图裁切，批注可编辑、删除，不附加整图或预览地址", async () => {
  const drawImage = vi.fn();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
    drawImage,
  } as unknown as CanvasRenderingContext2D);
  vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done) => {
    done(new Blob(["crop"], { type: "image/png" }));
  });
  const sessionId = "file-comment";
  const target = { kind: "fs", path: "/repo/shot.png" } as const;
  useComposer.getState().setText(sessionId, "对齐地图");
  const view = render(<FileImage target={target} sessionId={sessionId} alt="地图" selectable />, {
    wrapper: TooltipProvider,
  });
  try {
    const image = view.getByAltText("地图");
    selectRegion(image);
    expect(drawImage).toHaveBeenCalledWith(image, 0, 120, 800, 300, 0, 0, 800, 300);
    expect(view.queryByRole("dialog", { name: "地图" })).toBeNull();
    const editor = view.getByRole("textbox");
    const add = view.getByRole("button", { name: t("ic.add") });
    expect(add.hasAttribute("disabled")).toBe(true);
    fireEvent.change(editor, { target: { value: "挪到左边" } });
    await waitFor(() => expect(add.hasAttribute("disabled")).toBe(false));
    fireEvent.click(add);
    const marker = view.getByRole("button", { name: t("ic.edit", { text: "挪到左边" }) });
    expect(marker.style.top).toBe("20%");
    expect(marker.style.width).toBe("80%");
    fireEvent.click(marker);
    const edit = view.getByRole("textbox");
    fireEvent.change(edit, { target: { value: "  改成草地  " } });
    fireEvent.keyDown(edit, { key: "Enter" });
    const { text, images, files } = useComposer.getState().drafts[sessionId];
    expect(text).toBe("对齐地图");
    expect(toInput(text, images, files)).toEqual([
      {
        type: "text",
        text: '对齐地图\n#1 (crop of "/repo/shot.png", 1000×600 px, top-left x=0 y=120, width=800 height=300): 改成草地',
      },
      {
        type: "image",
        number: 1,
        source: { Base64: { media_type: "image/png", data: btoa("crop") } },
      },
    ]);
    fireEvent.click(view.getByRole("button", { name: t("ic.edit", { text: "改成草地" }) }));
    fireEvent.click(view.getByRole("button", { name: t("common.delete") }));
    expect(useComposer.getState().drafts[sessionId].images).toEqual([]);
  } finally {
    view.unmount();
    useComposer.getState().dropSession(sessionId);
    vi.restoreAllMocks();
  }
});

it("灯箱切换批注时保留缩放；裁图失败不入草稿，Esc 只取消选区", async () => {
  const context = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  const onOpenChange = vi.fn();
  const view = render(
    <ImagePreviewDialog
      open
      src="shot.png"
      alt="地图"
      title="地图"
      onOpenChange={onOpenChange}
      commentTarget={{ draftKey: "zoom-comment", origin: "tool:1", name: "地图" }}
    />,
    { wrapper: TooltipProvider },
  );
  try {
    fireEvent.doubleClick(view.getByAltText("地图"));
    const toggle = view.getByRole("button", { name: t("ic.comment") });
    fireEvent.click(toggle);
    selectRegion(view.getByAltText("地图"));
    expect((await view.findByRole("alert")).textContent).toBe(t("ic.crop_failed"));
    fireEvent.keyDown(view.getByRole("textbox"), { key: "Escape" });
    expect(view.queryByRole("textbox")).toBeNull();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(useComposer.getState().drafts["zoom-comment"]).toBeUndefined();
    fireEvent.click(toggle);
    expect(scaleOf(view.getByAltText("地图"))).toBe(2);
  } finally {
    view.unmount();
    context.mockRestore();
  }
});
