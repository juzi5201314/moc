import { nanoid } from "nanoid";
import { t } from "@/lib/i18n";
import type { ImageSource } from "@/protocol/types";
import type { Attachment as ComposerAttachment } from "@/store/composer";

type Base64Image = Extract<ImageSource, { Base64: unknown }>["Base64"];

// 超过 4 KiB 的 Base64 图片按对象身份缓存为短 Blob URL，避免在 React Fiber 与 DOM 属性中反复展平拷贝大字符串。
const BLOB_URL_MIN_CHARS = 4096;
const cachedImageSrc = new WeakMap<Base64Image, string>();
const blobSourceRefs = new Map<string, WeakRef<Base64Image>>();
const blobCleanup =
  typeof FinalizationRegistry !== "undefined"
    ? new FinalizationRegistry<string>((url) => {
        blobSourceRefs.delete(url);
        if (typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
          URL.revokeObjectURL(url);
        }
      })
    : null;

/** 返回持久化安全的图片地址（外链原样返回，Base64 拼为 `data:` URI），供画板持久化与导出使用。 */
export function imageDataUrl(source: ImageSource): string {
  return "Url" in source
    ? source.Url
    : `data:${source.Base64.media_type};base64,${source.Base64.data}`;
}

/** 将 `imageSrc` 生成的会话内 `blob:` 地址按需还原为持久化 `data:` URI；其他地址原样返回。 */
export function resolvePersistentImageSrc(src: string): string {
  const base64 = blobSourceRefs.get(src)?.deref();
  if (!base64) return src;
  return `data:${base64.media_type};base64,${base64.data}`;
}

function decodeImageBytes(data: string): Uint8Array<ArrayBuffer> {
  // 原生解码直接写入字节数组，避免首次显示大图时分配中间字符串并逐字节复制。
  if ("fromBase64" in Uint8Array && typeof Uint8Array.fromBase64 === "function") {
    return Uint8Array.fromBase64(data);
  }
  const binary = atob(data);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

function createBase64BlobUrl(base64: Base64Image): string | null {
  if (
    base64.data.length < BLOB_URL_MIN_CHARS ||
    !blobCleanup ||
    typeof WeakRef === "undefined" ||
    typeof URL === "undefined" ||
    typeof URL.createObjectURL !== "function" ||
    typeof atob !== "function" ||
    typeof Blob === "undefined"
  ) {
    return null;
  }
  try {
    const bytes = decodeImageBytes(base64.data);
    const url = URL.createObjectURL(new Blob([bytes], { type: base64.media_type }));
    blobSourceRefs.set(url, new WeakRef(base64));
    blobCleanup.register(base64, url);
    return url;
  } catch {
    return null;
  }
}

export function imageSrc(source: ImageSource): string {
  if ("Url" in source) return source.Url;
  const base64 = source.Base64;
  const cached = cachedImageSrc.get(base64);
  if (cached !== undefined) return cached;
  const resolved = createBase64BlobUrl(base64) ?? `data:${base64.media_type};base64,${base64.data}`;
  cachedImageSrc.set(base64, resolved);
  return resolved;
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
  number = index + 1,
): ImageCommentTarget {
  return { draftKey, origin: `message:${messageId}:${index}`, name: `message image ${number}` };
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
