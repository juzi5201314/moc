import { type CSSProperties, type PointerEvent, useRef, useState } from "react";
import type { ZoomContentProps } from "@/components/common/zoom-preview";
import { Button } from "@/components/ui/button";
import { Popover, PopoverAnchor, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Textarea } from "@/components/ui/textarea";
import { useT } from "@/lib/i18n";
import {
  cropImage,
  type ImageCommentTarget,
  type ImageRegion,
  imagePoint,
  imageRegion,
} from "@/lib/image-attachments";
import { cn } from "@/lib/utils";
import { type Attachment, useComposer } from "@/store/composer";
import { useTranscript } from "@/store/transcript";

function regionStyle({ x, y, width, height, imageWidth, imageHeight }: ImageRegion): CSSProperties {
  return {
    left: `${(x / imageWidth) * 100}%`,
    top: `${(y / imageHeight) * 100}%`,
    width: `${(width / imageWidth) * 100}%`,
    height: `${(height / imageHeight) * 100}%`,
  };
}

type Selection = {
  region: ImageRegion;
  /** 松手后异步编码，undefined 表示尚未完成，null 表示浏览器无法裁图。 */
  crop?: Attachment | null;
};

function CommentEditor({
  target,
  region,
  crop,
  onClose,
}: Selection & { target: ImageCommentTarget; onClose: () => void }) {
  const t = useT();
  const [body, setBody] = useState(crop?.comment?.text ?? "");
  const { draftKey, origin, name } = target;
  const submit = () => {
    const text = body.trim();
    if (!crop || !text) return;
    const composer = useComposer.getState();
    const comment = { origin, name, region, text };
    if (crop.comment) composer.updateImage(draftKey, crop.id, { comment });
    else
      composer.addImage(
        draftKey,
        { ...crop, comment },
        useTranscript.getState().bySession[draftKey]?.userImageCount,
      );
    onClose();
  };

  return (
    <PopoverContent
      align="start"
      collisionPadding={12}
      sideOffset={8}
      updatePositionStrategy="always"
      aria-label={t("ic.comment")}
      className={cn(
        "flex max-h-[calc(100dvh-24px)] w-[min(26rem,calc(100dvw-24px))] flex-col gap-2 overflow-y-auto p-2",
        // 选区上下都放不下时，只向选区内平移溢出的高度，保留视口边距。
        "data-[side=top]:translate-y-[max(0px,100%_-_var(--radix-popover-content-available-height))]",
        "data-[side=bottom]:translate-y-[min(0px,var(--radix-popover-content-available-height)_-_100%)]",
      )}
    >
      <Textarea
        aria-label={t("ic.placeholder")}
        placeholder={t("ic.placeholder")}
        rows={1}
        className="max-h-[30dvh] min-h-9 resize-none"
        value={body}
        onChange={(event) => setBody(event.target.value)}
        onKeyDown={(event) => {
          if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
          event.preventDefault();
          event.stopPropagation();
          submit();
        }}
      />
      {crop === null && (
        <p role="alert" className="px-1 text-xs text-destructive">
          {t("ic.crop_failed")}
        </p>
      )}
      <div className="flex items-center justify-between gap-2">
        {crop?.comment && (
          <Button
            type="button"
            size="sm"
            variant="destructive"
            className="mr-auto"
            onClick={() => {
              useComposer.getState().removeImage(draftKey, crop.id);
              onClose();
            }}
          >
            {t("common.delete")}
          </Button>
        )}
        <Button type="button" size="sm" variant="ghost" onClick={onClose}>
          {t("common.cancel")}
        </Button>
        <Button type="button" size="sm" disabled={!crop || !body.trim()} onClick={submit}>
          {t(crop?.comment ? "common.save" : "ic.add")}
        </Button>
      </div>
    </PopoverContent>
  );
}

/** 输入框内即使原图已关闭，也能核对、修改或撤掉批注。 */
export function ImageCommentChip({ draftKey, image }: { draftKey: string; image: Attachment }) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const { comment } = image;
  if (!comment) return null;
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-label={t("ic.edit", { text: comment.text })}
          title={comment.name}
          className="flex h-full min-w-0 flex-col justify-center rounded-r-lg px-2 text-left text-xs hover:bg-accent focus-visible:bg-accent"
        >
          <span className="w-full truncate text-2xs text-muted-foreground" dir="rtl">
            <bdi>{comment.name}</bdi>
          </span>
          <span className="w-full truncate">{comment.text}</span>
        </button>
      </PopoverTrigger>
      {open && (
        <CommentEditor
          target={{ draftKey, origin: comment.origin, name: comment.name }}
          region={comment.region}
          crop={image}
          onClose={() => setOpen(false)}
        />
      )}
    </Popover>
  );
}

type Drag = {
  pointerId: number;
  x: number;
  y: number;
  start: ReturnType<typeof imagePoint>;
};

/** 文件面板与灯箱共用：图和选框一起缩放，编辑器通过锚点浮在视口中，不跟随图片放大。 */
export function ImageCommentSurface({
  target,
  src,
  alt,
  className,
  onPreview,
  onError,
  content,
  zoom = 1,
}: {
  target: ImageCommentTarget;
  src: string;
  alt: string;
  className: string;
  onPreview?: () => void;
  onError?: () => void;
  content?: ZoomContentProps;
  zoom?: number;
}) {
  const t = useT();
  const imageRef = useRef<HTMLImageElement>(null);
  const drag = useRef<Drag | null>(null);
  const suppressClick = useRef(false);
  const [box, setBox] = useState<ImageRegion | null>(null);
  const [selection, setSelection] = useState<Selection | null>(null);
  const images = useComposer((state) => state.drafts[target.draftKey]?.images);

  const start = (event: PointerEvent) => {
    const image = imageRef.current;
    if (event.button !== 0 || drag.current || !image?.naturalWidth || !image.naturalHeight) return;
    event.preventDefault();
    // 捕获在起手元素上，轻点仍能触发原来的预览或编辑，拖出图片也能结束框选。
    (event.target as Element).setPointerCapture?.(event.pointerId);
    suppressClick.current = false;
    drag.current = {
      pointerId: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      start: imagePoint(image, event),
    };
  };
  const cancel = (event: PointerEvent) => {
    if (drag.current?.pointerId !== event.pointerId) return;
    drag.current = null;
    setBox(null);
  };
  const move = (event: PointerEvent) => {
    const image = imageRef.current;
    const from = drag.current;
    if (!image || !from || from.pointerId !== event.pointerId) return null;
    const dx = Math.abs(event.clientX - from.x);
    const dy = Math.abs(event.clientY - from.y);
    if (Math.max(dx, dy) >= 4) suppressClick.current = true;
    if (dx < 4 || dy < 4) return null;
    return imageRegion(image, from.start, imagePoint(image, event));
  };
  const finish = (event: PointerEvent) => {
    const region = move(event);
    cancel(event);
    if (!region || !imageRef.current) return;
    const pending = { region };
    setSelection(pending);
    // 编码期间可以输入；取消或另选后，旧裁图不能覆盖新选区。
    void cropImage(imageRef.current, region)
      .catch(() => null)
      .then((crop) =>
        setSelection((current) => (current === pending ? { region, crop } : current)),
      );
  };

  const image = (
    <img
      ref={imageRef}
      crossOrigin={/^https?:\/\//i.test(src) ? "anonymous" : undefined}
      src={src}
      alt={alt}
      draggable={false}
      className={className}
      onError={onError}
    />
  );
  return (
    <div
      ref={content?.ref}
      style={content?.style}
      className={cn("relative block", content ? "shrink-0" : "my-2 max-w-full")}
    >
      <figure
        aria-label={t("ic.hint")}
        className="relative block touch-none cursor-crosshair select-none"
        onPointerDown={start}
        onPointerMove={(event) => {
          if (drag.current?.pointerId === event.pointerId) setBox(move(event));
        }}
        onPointerUp={finish}
        onPointerCancel={cancel}
        onLostPointerCapture={cancel}
        onClickCapture={(event) => {
          if (suppressClick.current && event.detail !== 0) {
            suppressClick.current = false;
            event.stopPropagation();
          }
        }}
      >
        {onPreview ? (
          <button
            type="button"
            aria-label={alt || t("th.image_preview")}
            className="block max-w-full cursor-crosshair overflow-hidden rounded-lg"
            onClick={onPreview}
          >
            {image}
          </button>
        ) : (
          image
        )}
        {images?.map((crop, index) => {
          const comment = crop.comment;
          if (comment?.origin !== target.origin) return null;
          return (
            <button
              type="button"
              key={crop.id}
              title={comment.text}
              aria-label={t("ic.edit", { text: comment.text })}
              className="absolute cursor-pointer border-solid border-brand bg-brand/10 hover:bg-brand/20 focus-visible:bg-brand/20"
              style={{ ...regionStyle(comment.region), borderWidth: 2 / zoom }}
              onClick={() => setSelection({ region: comment.region, crop })}
            >
              <span
                className="absolute top-0 left-0 origin-top-left rounded-br-md bg-brand px-1 text-2xs font-medium text-primary-foreground tabular-nums"
                style={{ transform: `scale(${1 / zoom})` }}
              >
                #{crop.number ?? index + 1}
              </span>
            </button>
          );
        })}
        {box && (
          <span
            className="pointer-events-none absolute border-solid border-brand bg-brand/15"
            style={{ ...regionStyle(box), borderWidth: 2 / zoom }}
          />
        )}
      </figure>
      {selection && (
        <Popover open onOpenChange={(open) => !open && setSelection(null)}>
          <PopoverAnchor
            className="pointer-events-none absolute border-solid border-brand bg-brand/20"
            style={{ ...regionStyle(selection.region), borderWidth: 2 / zoom }}
          />
          <CommentEditor target={target} {...selection} onClose={() => setSelection(null)} />
        </Popover>
      )}
    </div>
  );
}
