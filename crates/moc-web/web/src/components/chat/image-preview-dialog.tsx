// 图片旁和灯箱共用一组操作。轻点原图仍可缩放平移，点击批注直接进入框选。

import { MessageSquarePlusIcon, PenToolIcon } from "lucide-react";
import { type ReactNode, useState } from "react";
import { toast } from "sonner";
import { useFrozenValue } from "@/components/common/motion";
import { PreviewAction, ZoomPreviewDialog } from "@/components/common/zoom-preview";
import { useT } from "@/lib/i18n";
import { type ImageCommentTarget, resolvePersistentImageSrc } from "@/lib/image-attachments";
import { openSessionSketch } from "@/lib/sketch-actions";
import { cn } from "@/lib/utils";
import { useTranscript } from "@/store/transcript";
import { ImageCommentSurface } from "./image-comments";

type Placement = "inline" | "file" | "attachment";

type ImagePreviewProps = {
  alt: string;
  title: string;
  commentTarget?: ImageCommentTarget;
  /** 草稿附件保留矢量编辑与替换能力，Image Playground 使用自己的回填目标。 */
  onAnnotate?: () => void;
  annotateLabel?: string;
};

export function ImagePreview({
  children,
  placement = "inline",
  className,
  ...props
}: ImagePreviewProps & {
  src: string;
  placement?: Placement;
  className?: string;
  children: (preview: () => void) => ReactNode;
}) {
  const [open, setOpen] = useState(false);
  // 正文可能在 Markdown 段落内。文件面板则把按钮定位在面板右上角，留出整张图供拖选。
  const Frame = placement === "inline" ? "span" : "div";
  return (
    <Frame
      className={cn(
        "group/image block w-fit max-w-full",
        // 图片和按钮共用一个网格单元。窄图允许按钮换行，保留下方的预览点击区。
        placement === "inline" &&
          "grid grid-cols-1 items-end justify-items-start [&>button]:[grid-area:1/1]",
        placement === "attachment" && "relative flex items-center gap-2",
        className,
      )}
    >
      {children(() => setOpen(true))}
      <ImagePreviewDialog {...props} placement={placement} open={open} onOpenChange={setOpen} />
    </Frame>
  );
}

function ImageActions({
  onComment,
  commenting,
  onAnnotate,
  annotateLabel,
  placement,
}: {
  onComment?: () => void;
  commenting?: boolean;
  onAnnotate: () => void;
  annotateLabel: string;
  placement?: Placement;
}) {
  const t = useT();
  return (
    <>
      {/* 窄图折行时提示向外展开，草稿附件的两个提示都朝上避开缩略图。 */}
      {onComment && (
        <PreviewAction
          label={t("ic.comment")}
          pressed={commenting}
          onClick={onComment}
          tooltipSide={placement === "inline" || placement === "attachment" ? "top" : "bottom"}
        >
          <MessageSquarePlusIcon />
        </PreviewAction>
      )}
      <PreviewAction
        label={annotateLabel}
        onClick={onAnnotate}
        tooltipSide={placement === "attachment" ? "top" : "bottom"}
      >
        <PenToolIcon />
      </PreviewAction>
    </>
  );
}

export function ImagePreviewDialog({
  open,
  src,
  alt,
  title,
  onOpenChange,
  onAnnotate,
  annotateLabel,
  commentTarget,
  placement,
}: ImagePreviewProps & {
  open: boolean;
  src: string | null;
  onOpenChange: (open: boolean) => void;
  placement?: Placement;
}) {
  const t = useT();
  const displaySrc = useFrozenValue(src);
  const displayTitle = useFrozenValue(src ? title : null) ?? title;
  const displayAlt = useFrozenValue(src ? alt : null) ?? alt;
  const [commenting, setCommenting] = useState(false);
  const readOnly = useTranscript((state) =>
    Boolean(commentTarget && state.bySession[commentTarget.draftKey]?.readOnly),
  );
  const target = readOnly ? undefined : commentTarget;
  const actionLabel = annotateLabel ?? t("sk.annotate");
  const canAnnotate = src && !readOnly && (target || onAnnotate);
  const changeOpen = (next: boolean) => {
    if (!next) setCommenting(false);
    onOpenChange(next);
  };
  const annotate = () => {
    if (open) changeOpen(false);
    if (onAnnotate) onAnnotate();
    else if (target && src)
      openSessionSketch(target.draftKey, {
        backgroundImage: { src: resolvePersistentImageSrc(src) },
      });
  };

  return (
    <>
      {placement && target && src && (
        <span
          className={cn(
            "z-1 flex gap-1.5 [&>button]:size-7 [&>button]:shrink-0",
            open && "invisible",
            placement !== "file" &&
              "pointer-events-none opacity-0 transition-opacity group-hover/image:pointer-events-auto group-hover/image:opacity-100 group-focus-within/image:pointer-events-auto group-focus-within/image:opacity-100 [@media(hover:none)]:pointer-events-auto [@media(hover:none)]:opacity-100",
            placement === "file" && "absolute top-3 right-3",
            placement === "inline" &&
              "mb-10 max-w-full flex-wrap justify-end self-start justify-self-end p-1.5 [grid-area:1/1]",
            placement === "attachment" &&
              "absolute bottom-full left-1/2 -translate-x-1/2 pb-2 [@media(hover:none)]:static [@media(hover:none)]:translate-x-0 [@media(hover:none)]:pb-0",
          )}
        >
          <ImageActions
            onComment={() => {
              setCommenting(true);
              onOpenChange(true);
            }}
            onAnnotate={annotate}
            annotateLabel={actionLabel}
            placement={placement}
          />
        </span>
      )}
      <ZoomPreviewDialog
        open={open}
        onOpenChange={changeOpen}
        title={displayTitle}
        resetKey={displaySrc ?? ""}
        actions={
          canAnnotate && (
            <ImageActions
              onComment={target && (() => setCommenting((active) => !active))}
              commenting={commenting}
              onAnnotate={annotate}
              annotateLabel={actionLabel}
            />
          )
        }
      >
        {(content, zoom) => {
          if (!displaySrc) return null;
          const size = "block max-h-[86dvh] max-w-[92dvw] object-contain";
          if (commenting && target) {
            return (
              <>
                <span className="pointer-events-none absolute top-4 left-4 z-10 max-w-[calc(100%-11rem)] rounded-xl bg-popover/90 px-3 py-2 text-ui shadow-[var(--elevation-popover)]">
                  {t("ic.hint")}
                </span>
                <ImageCommentSurface
                  key={target.origin}
                  target={target}
                  src={displaySrc}
                  alt={displayAlt}
                  className={size}
                  content={content}
                  zoom={zoom}
                  onError={() => {
                    setCommenting(false);
                    toast.error(t("ic.crop_failed"));
                  }}
                />
              </>
            );
          }
          return (
            <img
              {...content}
              src={displaySrc}
              alt={displayAlt}
              draggable={false}
              className={cn(size, content.className)}
            />
          );
        }}
      </ZoomPreviewDialog>
    </>
  );
}
