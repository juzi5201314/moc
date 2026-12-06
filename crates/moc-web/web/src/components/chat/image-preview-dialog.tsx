// 图片大图预览模态：缩放、平移与关闭交互见 ZoomPreviewDialog，这里只放图与可选的涂鸦入口。

import { PenToolIcon } from "lucide-react";
import { useFrozenValue } from "@/components/common/motion";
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
  const displaySrc = useFrozenValue(src);
  const displayTitle = useFrozenValue(src ? title : null) ?? title;
  const displayAlt = useFrozenValue(src ? alt : null) ?? alt;
  const actionLabel = annotateLabel ?? t("sk.annotate");

  return (
    <ZoomPreviewDialog
      open={open}
      onOpenChange={onOpenChange}
      title={displayTitle}
      resetKey={displaySrc ?? ""}
      actions={
        onAnnotate &&
        displaySrc && (
          <PreviewAction label={actionLabel} onClick={onAnnotate}>
            <PenToolIcon />
          </PreviewAction>
        )
      }
    >
      {(content) =>
        displaySrc && (
          <img
            {...content}
            src={displaySrc}
            alt={displayAlt}
            draggable={false}
            className={cn("max-h-[86dvh] max-w-[92dvw] object-contain", content.className)}
          />
        )
      }
    </ZoomPreviewDialog>
  );
}
