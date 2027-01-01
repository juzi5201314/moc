import { FileTextIcon, XIcon } from "lucide-react";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import type { TextPaste } from "@/lib/pastes";

export function PastePreviews({
  pastes,
  imageCount,
  onChange,
  onRemove,
}: {
  pastes: readonly TextPaste[];
  imageCount: number;
  onChange: (id: string, content: string) => void;
  onRemove: (id: string) => void;
}) {
  const t = useT();
  const [opened, setOpened] = useState<string | null>(null);
  if (!pastes.length) return null;
  return (
    <div className="flex flex-wrap gap-3 px-4 pt-3">
      {pastes.map((paste, index) => {
        const label = `#${imageCount + index + 1}`;
        const stats = t("cb.paste_stats", paste);
        return (
          <div key={paste.id} className="group relative min-w-0 max-w-full">
            <Dialog
              open={opened === paste.id}
              onOpenChange={(open) => setOpened(open ? paste.id : null)}
            >
              <DialogTrigger asChild>
                <button
                  type="button"
                  aria-label={`${t("cb.pasted_text")} ${label}`}
                  className="flex w-56 max-w-full flex-col gap-1.5 rounded-lg bg-accent/60 px-3 py-2 text-left transition-colors hover:bg-accent"
                >
                  <span className="flex items-center gap-1.5 text-xs text-muted-foreground">
                    <FileTextIcon className="size-3.5" />
                    <span className="font-medium text-foreground">{label}</span>
                    <span className="ml-auto text-2xs">{stats}</span>
                  </span>
                  <span className="line-clamp-2 whitespace-pre-wrap break-all text-xs leading-5 text-muted-foreground">
                    {paste.preview}
                  </span>
                </button>
              </DialogTrigger>
              <DialogContent
                className="max-h-[90dvh] overflow-y-auto max-sm:p-4 sm:max-w-3xl"
                onOpenAutoFocus={(event) => {
                  event.preventDefault();
                  (event.target as HTMLElement).focus();
                }}
              >
                <DialogHeader className="pr-8">
                  <DialogTitle>
                    {label} · {t("cb.pasted_text")}
                  </DialogTitle>
                  <DialogDescription>
                    {stats} · {t("cb.paste_hint")}
                  </DialogDescription>
                </DialogHeader>
                <textarea
                  aria-label={`${t("cb.pasted_text")} ${label}`}
                  value={paste.content}
                  onChange={(event) => onChange(paste.id, event.target.value)}
                  rows={paste.lines}
                  spellCheck={false}
                  className="field-sizing-content max-h-[65dvh] w-full min-w-0 resize-none overflow-auto whitespace-pre-wrap break-all rounded-xl border-0 bg-code p-4 font-mono text-mono tracking-normal text-foreground outline-none"
                />
              </DialogContent>
            </Dialog>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              className="absolute -right-1.5 -top-1.5 rounded-full bg-popover shadow-[var(--elevation-popover)]"
              aria-label={t("cb.remove_paste", { name: label })}
              onClick={() => onRemove(paste.id)}
            >
              <XIcon />
            </Button>
          </div>
        );
      })}
    </div>
  );
}
