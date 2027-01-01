import {
  CheckIcon,
  LayoutGridIcon,
  Maximize2Icon,
  Minimize2Icon,
  SaveIcon,
  XIcon,
} from "lucide-react";
import { type ReactNode, useLayoutEffect, useState } from "react";
import { IconButton } from "@/components/common/icon-button";
import { SegmentedControl } from "@/components/settings/settings-controls";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle, useModalBackdropBlur } from "@/components/ui/dialog";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { ASPECT_DIMENSIONS, type AspectPreset, type SketchConfirmMode } from "./types";

const aspects = (Object.keys(ASPECT_DIMENSIONS) as AspectPreset[]).map((value) => ({
  value,
  label: value,
}));

type SketchFrameProps = {
  open: boolean;
  title?: string;
  children: ReactNode;
  aspect?: AspectPreset;
  onAspectChange: (aspect: AspectPreset) => void;
  mode?: SketchConfirmMode;
  onModeChange: (mode: SketchConfirmMode) => void;
  onAutoLayout?: () => void;
  onSaveVersion?: () => void;
  onConfirm: () => void;
  onClose: () => void;
  saveAndAttach: boolean;
  canSubmit: boolean;
  busy: boolean;
  dirty: boolean;
};

export function SketchFrame({
  open,
  title,
  children,
  aspect,
  onAspectChange,
  mode,
  onModeChange,
  onAutoLayout,
  onSaveVersion,
  onConfirm,
  onClose,
  saveAndAttach,
  canSubmit,
  busy,
  dirty,
}: SketchFrameProps) {
  const t = useT();
  const [fullscreen, setFullscreen] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const confirmLabel = saveAndAttach ? "Save & Attach" : "Confirm";

  // Excalidraw 将清空、导出等弹窗挂到 body。只锁住工作台，避免 Radix 拦截这些弹窗的指针和焦点。
  useModalBackdropBlur(open);
  useLayoutEffect(() => {
    const app = document.getElementById("root");
    if (!open || !app) return;
    const previous = app.inert;
    app.inert = true;
    return () => {
      app.inert = previous;
    };
  }, [open]);

  return (
    <Dialog open={open} modal={false}>
      <DialogContent
        showCloseButton={false}
        aria-modal="true"
        aria-describedby={undefined}
        onEscapeKeyDown={(event) => event.preventDefault()}
        onInteractOutside={(event) => event.preventDefault()}
        className="moc-sketch-overlay pointer-events-auto flex h-dvh max-w-none rounded-none bg-black/40 p-0 shadow-none sm:max-w-none"
      >
        <div
          className={cn(
            "m-auto flex size-full min-w-0 flex-col overflow-hidden bg-background",
            !fullscreen &&
              "md:h-[92dvh] md:w-[96dvw] md:max-w-[1600px] md:rounded-2xl md:shadow-[var(--elevation-dialog)]",
          )}
        >
          <TooltipProvider delayDuration={250}>
            <header className="flex shrink-0 flex-wrap items-center gap-2 border-b border-border-subtle px-3 py-2">
              <DialogTitle className="min-w-0 flex-1 truncate text-sm font-medium">
                {title || t("sk.title")}
              </DialogTitle>
              {(aspect || mode) && (
                <div
                  className="flex min-w-0 flex-wrap items-center gap-2 max-sm:order-last max-sm:basis-full"
                  inert={busy}
                >
                  {aspect && (
                    <SegmentedControl
                      ariaLabel="Aspect ratio"
                      value={aspect}
                      options={aspects}
                      onChange={onAspectChange}
                    />
                  )}
                  {mode && (
                    <SegmentedControl<SketchConfirmMode>
                      ariaLabel="Attachment mode"
                      value={mode}
                      options={[
                        { value: "replace", label: "Replace", title: t("sk.mode_replace_hint") },
                        { value: "append", label: "Append", title: t("sk.mode_append_hint") },
                      ]}
                      onChange={onModeChange}
                    />
                  )}
                </div>
              )}
              <div className="ml-auto flex flex-wrap items-center justify-end gap-1.5">
                {onAutoLayout && (
                  <IconButton
                    label={t("sk.auto_layout")}
                    size="md"
                    disabled={busy}
                    onClick={onAutoLayout}
                  >
                    <LayoutGridIcon />
                  </IconButton>
                )}
                {onSaveVersion && (
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <Button
                        variant="secondary"
                        size="sm"
                        aria-label={t("sk.save_version")}
                        disabled={!canSubmit || busy}
                        onClick={onSaveVersion}
                        className="max-md:size-8"
                      >
                        <SaveIcon />
                        <span className="hidden md:inline">{t("sk.save_version")}</span>
                      </Button>
                    </TooltipTrigger>
                    <TooltipContent side="bottom">{t("sk.save_version_hint")}</TooltipContent>
                  </Tooltip>
                )}
                <Tooltip>
                  <TooltipTrigger asChild>
                    <Button size="sm" disabled={!canSubmit || busy} onClick={onConfirm}>
                      <CheckIcon />
                      {confirmLabel}
                    </Button>
                  </TooltipTrigger>
                  <TooltipContent side="bottom">
                    {saveAndAttach ? t("sk.send_new_version_hint") : t("sk.confirm_hint")}
                  </TooltipContent>
                </Tooltip>
                <IconButton
                  label={fullscreen ? "Exit fullscreen" : "Fullscreen"}
                  size="md"
                  className="hidden md:inline-flex"
                  onClick={() => setFullscreen((value) => !value)}
                >
                  {fullscreen ? <Minimize2Icon /> : <Maximize2Icon />}
                </IconButton>
                <IconButton
                  label="Close"
                  size="md"
                  disabled={busy}
                  onClick={() => (dirty ? setConfirmDiscard(true) : onClose())}
                >
                  <XIcon />
                </IconButton>
              </div>
            </header>
            <div className="relative min-h-0 flex-1 overflow-hidden" inert={busy}>
              {children}
            </div>
          </TooltipProvider>
        </div>
        <AlertDialog open={confirmDiscard} onOpenChange={setConfirmDiscard}>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>{t("sk.title")}</AlertDialogTitle>
              <AlertDialogDescription>{t("sk.discard_prompt")}</AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel>{t("sk.keep_editing")}</AlertDialogCancel>
              <AlertDialogAction variant="destructive" onClick={onClose}>
                {t("sk.discard")}
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      </DialogContent>
    </Dialog>
  );
}
