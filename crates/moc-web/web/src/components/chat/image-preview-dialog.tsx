// 灯箱默认拖拽平移，切换到批注模式后在同一缩放位置框选。

import { MessageSquarePlusIcon, PenToolIcon } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { useFrozenValue } from "@/components/common/motion";
import { PreviewAction, ZoomPreviewDialog } from "@/components/common/zoom-preview";
import { useT } from "@/lib/i18n";
import type { ImageCommentTarget } from "@/lib/image-attachments";
import { cn } from "@/lib/utils";
import { useTranscript } from "@/store/transcript";
import { ImageCommentSurface } from "./image-comments";

type ImagePreviewDialogProps = {
  open: boolean;
  src: string | null;
  alt: string;
  title: string;
  onOpenChange: (open: boolean) => void;
  /** 可选涂鸦/编辑入口：点击在画板中打开此图。 */
  onAnnotate?: () => void;
  annotateLabel?: string;
  commentTarget?: ImageCommentTarget;
};

export function ImagePreviewDialog({
  open,
  src,
  alt,
  title,
  onOpenChange,
  onAnnotate,
  annotateLabel,
  commentTarget,
}: ImagePreviewDialogProps) {
  const t = useT();
  const displaySrc = useFrozenValue(src);
  const displayTitle = useFrozenValue(src ? title : null) ?? title;
  const displayAlt = useFrozenValue(src ? alt : null) ?? alt;
  const actionLabel = annotateLabel ?? t("sk.annotate");
  const [commenting, setCommenting] = useState(false);
  const readOnly = useTranscript((state) =>
    Boolean(commentTarget && state.bySession[commentTarget.draftKey]?.readOnly),
  );
  const target = readOnly ? undefined : commentTarget;

  return (
    <ZoomPreviewDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) setCommenting(false);
        onOpenChange(next);
      }}
      title={displayTitle}
      resetKey={displaySrc ?? ""}
      actions={
        <>
          {target && displaySrc && (
            <PreviewAction
              label={t("ic.comment")}
              pressed={commenting}
              onClick={() => setCommenting((active) => !active)}
            >
              <MessageSquarePlusIcon />
            </PreviewAction>
          )}
          {onAnnotate && displaySrc && (
            <PreviewAction
              label={actionLabel}
              onClick={() => {
                setCommenting(false);
                onAnnotate();
              }}
            >
              <PenToolIcon />
            </PreviewAction>
          )}
        </>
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
  );
}
