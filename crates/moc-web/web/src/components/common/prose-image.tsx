// 正文图片按原始比例缩放到正文列内，点击复用附件的大图预览。

import { useId, useState } from "react";
import { ImageCommentSurface } from "@/components/chat/image-comments";
import { ImagePreviewDialog } from "@/components/chat/image-preview-dialog";
import { useT } from "@/lib/i18n";

export function ProseImage({
  src,
  alt = "",
  title,
  pending = false,
  sessionId,
  file,
  selectable,
}: {
  src?: string;
  alt?: string;
  title?: string;
  pending?: boolean;
  sessionId: string | null;
  file?: string;
  selectable?: boolean;
}) {
  const t = useT();
  const id = useId();
  const [failedSrc, setFailedSrc] = useState<string | null>(null);
  const [preview, setPreview] = useState(false);
  const label = alt || title || t("th.image_preview");

  if (!src || failedSrc === src) {
    return (
      <span className="text-muted-foreground" role="status">
        {pending ? t("common.loading") : t("msg.image_unavailable")}
        {alt ? ` · ${alt}` : ""}
      </span>
    );
  }
  const commentTarget = sessionId
    ? {
        draftKey: sessionId,
        origin: file ? `file:${file}` : `inline:${id}`,
        name: file ?? "inline image",
      }
    : undefined;
  const size = "block h-auto max-h-[70dvh] w-auto max-w-full object-contain";
  return (
    <>
      {selectable && commentTarget ? (
        <ImageCommentSurface
          target={commentTarget}
          src={src}
          alt={alt}
          className={size}
          onPreview={() => setPreview(true)}
          onError={() => setFailedSrc(src)}
        />
      ) : (
        <button
          type="button"
          aria-label={label}
          title={title ?? t("th.image_preview")}
          className="my-2 block max-w-full cursor-zoom-in overflow-hidden rounded-lg"
          onClick={() => setPreview(true)}
        >
          <img
            data-streamdown="image"
            src={src}
            alt={alt}
            loading="lazy"
            decoding="async"
            className={size}
            onError={() => setFailedSrc(src)}
          />
        </button>
      )}
      <ImagePreviewDialog
        open={preview}
        src={src}
        alt={label}
        title={label}
        commentTarget={commentTarget}
        onOpenChange={setPreview}
      />
    </>
  );
}
