// 画板跨组件快捷动作：编排 Agent 会话草稿与 Image Playground 的草图回填，避免 store 间循环依赖。

import { nanoid } from "nanoid";
import { toast } from "sonner";
import type { SketchResult } from "@/components/sketch/types";
import { t } from "@/lib/i18n";
import { leadSelector, parseSelector } from "@/lib/models";
import { insertToken, uniqueRefName } from "@/lib/refs";
import { uploadSessionFile } from "@/lib/web-api";
import { useComposer } from "@/store/composer";
import { selectModels, useConnection } from "@/store/connection";
import { PLAYGROUND_DRAFT_ID, useImagePlayground } from "@/store/image-playground";
import { openSketch } from "@/store/sketch";
import { useTranscript } from "@/store/transcript";
import { requestComposerFocus } from "@/store/ui";

function sessionAcceptsImages(sessionId: string): boolean {
  const modelSelector = useTranscript.getState().bySession[sessionId]?.info.model ?? "";
  const models = selectModels(useConnection.getState());
  const model = parseSelector(leadSelector(modelSelector), models).model;
  return !model?.inputs || model.inputs.includes("image");
}

/** 将画板确认导出的图片追加到指定 Agent 会话草稿末尾，并自动插入 `#N` 或文件引用。 */
export function appendSketchToSession(sessionId: string, result: SketchResult): void {
  const composer = useComposer.getState();
  const currentText = composer.drafts[sessionId]?.text ?? "";

  if (sessionAcceptsImages(sessionId)) {
    composer.addImage(sessionId, {
      id: nanoid(),
      name: result.file.name,
      source: { Base64: { media_type: result.mediaType, data: result.base64 } },
      sketch: result.document,
    });
    const index = useComposer.getState().drafts[sessionId]?.images.length ?? 1;
    const next = insertToken(currentText, currentText.length, `#${index}`);
    composer.setText(sessionId, next.text);
    requestComposerFocus();
    return;
  }

  // 当前模型不支持图片输入时，遵循 ComposerBar 降级语义作为文件引用
  const taken = (composer.drafts[sessionId]?.files ?? []).map((entry) => entry.name);
  const refName = uniqueRefName(result.file.name, taken);
  const id = nanoid();
  if (sessionId === "draft-session") {
    composer.addFile(sessionId, { id, name: refName, size: result.file.size, blob: result.file });
  } else {
    composer.addFile(sessionId, { id, name: refName, size: result.file.size, uploading: true });
    void uploadSessionFile(sessionId, result.file)
      .then((stored) =>
        useComposer
          .getState()
          .updateFile(sessionId, id, { path: stored.path, size: stored.size, uploading: false }),
      )
      .catch((error) => {
        useComposer.getState().removeFile(sessionId, id);
        toast.error(
          t("cb.upload_failed", {
            name: result.file.name,
            error: error instanceof Error ? error.message : String(error),
          }),
        );
      });
  }
  const next = insertToken(currentText, currentText.length, `#${refName}`);
  composer.setText(sessionId, next.text);
  requestComposerFocus();
}

/** 为 Agent 会话打开画板（新建空白或以历史/工具图片打底标注），确认后追加进输入框草稿。 */
export function openSessionSketch(
  sessionId: string,
  options?: { backgroundImage?: { src: string; name?: string }; defaultName?: string },
): void {
  if (useTranscript.getState().bySession[sessionId]?.readOnly) return;
  openSketch({
    backgroundImage: options?.backgroundImage,
    defaultName: options?.defaultName ?? options?.backgroundImage?.name,
    allowReplace: false,
    onConfirm: (result) => {
      appendSketchToSession(sessionId, result);
    },
  });
}

/** 在 Image Playground 中对已有生成图/收藏图发起「涂鸦标注编辑」，确认后切回生成页并附加为参考图。 */
export function openPlaygroundAnnotate(image: { src: string; name: string }): void {
  const store = useImagePlayground.getState();
  const targetSessionId = store.activeSessionId ?? PLAYGROUND_DRAFT_ID;
  store.setLightbox(null);
  openSketch({
    backgroundImage: { src: image.src, name: image.name },
    defaultName: image.name,
    allowReplace: false,
    onConfirm: (result) => {
      const pg = useImagePlayground.getState();
      const sid = pg.activeSessionId ?? targetSessionId;
      pg.setView("generate");
      pg.addSketchUpload(sid, result.file, result.document);
    },
  });
}
