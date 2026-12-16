import { nanoid } from "nanoid";
import { t } from "@/lib/i18n";
import type { ImageSource } from "@/protocol/types";
import type { Attachment as ComposerAttachment } from "@/store/composer";

export function imageSrc(source: ImageSource): string {
  return "Url" in source
    ? source.Url
    : `data:${source.Base64.media_type};base64,${source.Base64.data}`;
}

/** origin 仅供草稿定位原图。发给模型的 name 是文件路径、资源 URI 或图片说明，不能用带鉴权的预览地址。 */
export type ImageCommentTarget = { draftKey: string; origin: string; name: string };

/** 坐标以原图左上角为原点，和实际裁切用的是同一组像素边界。 */
export type ImageRegion = {
  x: number;
  y: number;
  width: number;
  height: number;
  imageWidth: number;
  imageHeight: number;
};

export type ImageComment = Omit<ImageCommentTarget, "draftKey"> & {
  region: ImageRegion;
  text: string;
};

export function messageImageTarget(
  draftKey: string,
  messageId: string,
  index: number,
): ImageCommentTarget {
  return { draftKey, origin: `message:${messageId}:${index}`, name: `message image ${index + 1}` };
}

export function imagePoint(image: HTMLImageElement, event: { clientX: number; clientY: number }) {
  const rect = image.getBoundingClientRect();
  const x = (event.clientX - rect.left) / rect.width;
  const y = (event.clientY - rect.top) / rect.height;
  return { x: Math.max(0, Math.min(1, x)), y: Math.max(0, Math.min(1, y)) };
}

export function imageRegion(
  image: HTMLImageElement,
  from: { x: number; y: number },
  to: { x: number; y: number },
): ImageRegion {
  const { naturalWidth: imageWidth, naturalHeight: imageHeight } = image;
  const x = Math.min(imageWidth - 1, Math.round(Math.min(from.x, to.x) * imageWidth));
  const y = Math.min(imageHeight - 1, Math.round(Math.min(from.y, to.y) * imageHeight));
  const width = Math.max(1, Math.round(Math.max(from.x, to.x) * imageWidth) - x);
  const height = Math.max(1, Math.round(Math.max(from.y, to.y) * imageHeight) - y);
  return { x, y, width, height, imageWidth, imageHeight };
}

export function readImage(file: File): Promise<ComposerAttachment> {
  const { promise, resolve, reject } = Promise.withResolvers<ComposerAttachment>();
  const reader = new FileReader();
  reader.onload = () => {
    const match =
      typeof reader.result === "string" ? /^data:([^;]+);base64,(.*)$/s.exec(reader.result) : null;
    if (!match) {
      reject(new Error(file.name));
      return;
    }
    resolve({
      id: nanoid(),
      name: file.name || t("cb.pasted_image"),
      source: { Base64: { media_type: match[1], data: match[2] } },
    });
  };
  reader.onerror = () => reject(new Error(file.name));
  reader.readAsDataURL(file);
  return promise;
}

/** 直接从已加载的原图取样，不截取页面，也不把选框和其它批注画进附件。 */
export async function cropImage(image: HTMLImageElement, region: ImageRegion) {
  const { x, y, width, height } = region;
  // 与 moc-llm 的像素、长边上限对齐，避免为大图分配模型用不到的画布。
  const scale = Math.min(1, 1568 / Math.sqrt(width * height), 8192 / Math.max(width, height));
  const canvas = document.createElement("canvas");
  canvas.width = Math.max(1, Math.round(width * scale));
  canvas.height = Math.max(1, Math.round(height * scale));
  const context = canvas.getContext("2d");
  if (!context) throw new Error("Canvas 2D unavailable");
  context.drawImage(image, x, y, width, height, 0, 0, canvas.width, canvas.height);
  const blob = await new Promise<Blob>((resolve, reject) => {
    canvas.toBlob(
      (png) => (png ? resolve(png) : reject(new Error("PNG encoding failed"))),
      "image/png",
    );
  });
  return readImage(new File([blob], "region.png", { type: "image/png" }));
}
