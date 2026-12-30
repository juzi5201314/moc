// 画板跨组件快捷动作：编排 Agent 会话草稿、不可变历史版本保存与 Image Playground 的草图回填。

import { nanoid } from "nanoid";
import { toast } from "sonner";
import type { SketchDocument, SketchResult } from "@/components/sketch/types";
import { t } from "@/lib/i18n";
import { insertToken } from "@/lib/refs";
import { shouldAutoPersistSketch } from "@/lib/sketch-uri";
import { useComposer } from "@/store/composer";
import { PLAYGROUND_DRAFT_ID, useImagePlayground } from "@/store/image-playground";
import { openSketch } from "@/store/sketch";
import { saveNextSketchVersion } from "@/store/sketch-artifacts";
import { useTranscript } from "@/store/transcript";
import { requestComposerFocus } from "@/store/ui";

const INLINE_IMAGE_URL_RE = /^(?:data:|blob:)/i;

/**
 * 序列化待保存至 `artifact://sketches/<name>.json` 的文档：
 * 保留全部矢量元素与元信息，若底图是内联 `data:` Base64 或会话内 `blob:` 地址则剔除以防污染上下文或跨重载失效（视觉由 `#N` PNG 传递）。
 */
export function serializeSketchForArtifact(doc: SketchDocument, title?: string): string {
  const cleanedBg =
    doc.backgroundImage && !INLINE_IMAGE_URL_RE.test(doc.backgroundImage.src)
      ? doc.backgroundImage
      : null;
  const cleanedElements = doc.elements.map((el) =>
    el.kind === "image" && INLINE_IMAGE_URL_RE.test(el.src) ? { ...el, src: "" } : el,
  );
  const payload: SketchDocument = {
    ...doc,
    title: doc.title?.trim() || title?.trim() || undefined,
    backgroundImage: cleanedBg,
    elements: cleanedElements,
  };
  return JSON.stringify(payload, null, 2);
}

/** 将画板结果保存为不可变新版本（严格 `create_only`，不覆写历史版本）。 */
export async function persistSketchSnapshot(
  sessionId: string,
  doc: SketchDocument,
  options?: { sourceUri?: string; title?: string; defaultBase?: string },
): Promise<string | null> {
  if (!sessionId || sessionId === "draft-session") return null;
  const content = serializeSketchForArtifact(doc, options?.title);
  const saved = await saveNextSketchVersion(sessionId, content, {
    baseUri: options?.sourceUri,
    title: doc.title ?? options?.title,
    defaultBase: options?.defaultBase ?? "sketch",
  });
  return saved.uri;
}

/**
 * 将画板确认导出的图片追加到指定 Agent 会话草稿末尾，自动插入 `#N`；
 * 对可完整持久化的矢量画板同步保存不可变新版本 `artifact://sketches/<base>-vN.json` 并附带引用，
 * 让助手同时获得视觉画面（PNG）与精确矢量结构（JSON）。
 */
export async function appendSketchToSession(
  sessionId: string,
  result: SketchResult,
  options?: { sourceUri?: string; title?: string; autoPersist?: boolean },
): Promise<void> {
  const composer = useComposer.getState();
  let savedUri: string | null = null;
  if (
    options?.autoPersist !== false &&
    sessionId &&
    sessionId !== "draft-session" &&
    shouldAutoPersistSketch(result.document, options?.sourceUri)
  ) {
    try {
      savedUri = await persistSketchSnapshot(sessionId, result.document, {
        sourceUri: options?.sourceUri,
        title: result.document.title ?? options?.title,
      });
    } catch (error) {
      toast.error(
        t("sk.save_version_failed", {
          error: error instanceof Error ? error.message : String(error),
        }),
      );
    }
  }

  composer.addImage(sessionId, {
    id: nanoid(),
    name: result.file.name,
    source: { Base64: { media_type: result.mediaType, data: result.base64 } },
    sketch: result.document,
    sketchUri: savedUri ?? undefined,
  });
  const index = useComposer.getState().drafts[sessionId]?.images.length ?? 1;
  let currentText = useComposer.getState().drafts[sessionId]?.text ?? "";
  let next = insertToken(currentText, currentText.length, `#${index}`);
  currentText = next.text;
  if (savedUri) {
    next = insertToken(currentText, currentText.length, savedUri);
    currentText = next.text;
  }
  composer.setText(sessionId, currentText);
  requestComposerFocus();
}

/** 为 Agent 会话打开空白画板或以历史/工具图片打底标注，确认后保存新版本并追加进输入框草稿。 */
export function openSessionSketch(
  sessionId: string,
  options?: { backgroundImage?: { src: string; name?: string }; defaultName?: string },
): void {
  if (useTranscript.getState().bySession[sessionId]?.readOnly) return;
  openSketch({
    sessionId,
    backgroundImage: options?.backgroundImage,
    defaultCanvasMode: "infinite",
    draftScope: "chat",
    defaultName: options?.defaultName ?? options?.backgroundImage?.name,
    allowReplace: false,
    onConfirm: async (result) => {
      await appendSketchToSession(sessionId, result, {
        title: options?.defaultName ?? options?.backgroundImage?.name,
        autoPersist: !options?.backgroundImage,
      });
    },
    onSaveVersion:
      sessionId && sessionId !== "draft-session"
        ? async (result) => {
            const uri = await persistSketchSnapshot(sessionId, result.document, {
              title: options?.defaultName ?? options?.backgroundImage?.name,
            });
            if (uri) {
              toast.success(t("sk.save_version_ok", { uri }), { position: "bottom-center" });
            }
          }
        : undefined,
  });
}

/** 从对话流内联画板或侧栏预览一键进入无损二次编辑，确认后自动保存新版本并支持发回助手继续协作。 */
export function openSketchForEdit(
  sessionId: string | undefined,
  doc: SketchDocument,
  options?: { sourceUri?: string; title?: string },
): void {
  const effectiveSession = sessionId && sessionId !== "draft-session" ? sessionId : undefined;
  const readOnly = effectiveSession
    ? Boolean(useTranscript.getState().bySession[effectiveSession]?.readOnly)
    : false;
  const resolvedTitle = doc.title?.trim() || options?.title?.trim();

  openSketch({
    sessionId: effectiveSession,
    initialDocument: {
      ...doc,
      title: resolvedTitle,
    },
    sourceUri: options?.sourceUri,
    title: resolvedTitle,
    defaultCanvasMode: doc.backgroundImage ? "fixed" : "infinite",
    draftScope: "chat",
    defaultName: resolvedTitle,
    allowReplace: false,
    onConfirm: async (result) => {
      if (effectiveSession && !readOnly) {
        await appendSketchToSession(effectiveSession, result, {
          sourceUri: options?.sourceUri,
          title: resolvedTitle,
        });
      }
    },
    onSaveVersion:
      effectiveSession && !readOnly
        ? async (result) => {
            const uri = await persistSketchSnapshot(effectiveSession, result.document, {
              sourceUri: options?.sourceUri,
              title: resolvedTitle,
            });
            if (uri) {
              toast.success(t("sk.save_version_ok", { uri }), { position: "bottom-center" });
            }
          }
        : undefined,
  });
}

/** 在 Image Playground 中对已有生成图/收藏图发起「涂鸦标注编辑」，确认后切回生成页并附加为参考图。 */
export function openPlaygroundAnnotate(image: { src: string; name: string }): void {
  const store = useImagePlayground.getState();
  const targetSessionId = store.activeSessionId ?? PLAYGROUND_DRAFT_ID;
  store.setLightbox(null);
  openSketch({
    backgroundImage: { src: image.src, name: image.name },
    defaultCanvasMode: "fixed",
    draftScope: "playground",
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
