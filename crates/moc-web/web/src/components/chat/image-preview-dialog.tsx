// 图片大图预览模态：缩放、平移与关闭交互见 ZoomPreviewDialog，这里只放图与可选的涂鸦入口。

import { PenToolIcon } from "lucide-react";
import { PreviewAction, ZoomPreviewDialog } from "@/components/common/zoom-preview";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";

type ImagePreviewDialogProps = {
  open: boolean;
  src: string | null;
  alt: string;
  title: string;
  onOpenChange: (open: boolean) => void;
  /** 可选涂鸦/编辑入口：点击在画板中打开此图。 */
  onAnnotate?: () => void;
  annotateLabel?: string;
};

export function ImagePreviewDialog({
  open,
  src,
  alt,
  title,
  onOpenChange,
  onAnnotate,
  annotateLabel,
}: ImagePreviewDialogProps) {
  const t = useT();
  const actionLabel = annotateLabel ?? t("sk.annotate");

  return (
    <ZoomPreviewDialog
      open={open}
      onOpenChange={onOpenChange}
      title={title}
      resetKey={src ?? ""}
      actions={
        onAnnotate &&
        src && (
          <PreviewAction label={actionLabel} onClick={onAnnotate}>
            <PenToolIcon />
          </PreviewAction>
        )
      }
    >
      {(content) =>
        src && (
          <img
            {...content}
            src={src}
            alt={alt}
            draggable={false}
            className={cn("max-h-[86dvh] max-w-[92dvw] object-contain", content.className)}
          />
        )
      }
    </ZoomPreviewDialog>
  );
}
