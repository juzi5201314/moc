import { useId, useState } from "react";
import { useFrozenValue } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import type { WorkspaceWorktreeOpenResult, WorktreeOpenConfirmation } from "@/protocol/types";

type Preview = Extract<WorkspaceWorktreeOpenResult, { outcome: "needs_confirmation" }>;
export type WorktreeReview =
  | (Preview & { base: string; refreshed: boolean })
  | { unsaved: string[] };

type Actions = {
  busy: boolean;
  disabled?: boolean;
  onCancel: () => void;
  onConfirm: (confirmation: WorktreeOpenConfirmation) => void;
};

export function SessionWorktreeDialog({
  review,
  ...actions
}: Actions & { review: WorktreeReview | null }) {
  const t = useT();
  const display = useFrozenValue(review);
  if (!display) return null;
  return (
    <Dialog
      open={review !== null}
      onOpenChange={(open) => {
        if (!open && !actions.busy) actions.onCancel();
      }}
    >
      <DialogContent showCloseButton={!actions.busy} className="max-h-[90dvh] overflow-y-auto">
        <DialogHeader className="min-w-0">
          <DialogTitle>{t("wt.confirm_title")}</DialogTitle>
          <DialogDescription className="break-words">
            {"unsaved" in display
              ? t("wt.confirm_unsaved")
              : t("wt.confirm_desc", { base: display.base })}
          </DialogDescription>
        </DialogHeader>
        {"unsaved" in display ? (
          <ul className="min-w-0 rounded-xl bg-code px-3 py-2 font-mono text-xs">
            {display.unsaved.map((path) => (
              <li key={path} className="break-all">
                {path}
              </li>
            ))}
          </ul>
        ) : (
          <FileSelection preview={display} {...actions} />
        )}
      </DialogContent>
    </Dialog>
  );
}

function FileSelection({
  preview,
  busy,
  disabled,
  onCancel,
  onConfirm,
}: Actions & { preview: Preview & { refreshed: boolean } }) {
  const t = useT();
  const prefix = useId();
  const [selected, setSelected] = useState(
    () =>
      new Set(
        preview.files.filter((file) => file.recorded && file.copy_id).map((file) => file.path),
      ),
  );
  const copyIds = preview.files.flatMap(({ path, copy_id }) =>
    copy_id && selected.has(path) ? [copy_id] : [],
  );
  return (
    <>
      {preview.refreshed && (
        <p role="alert" className="text-xs text-warn">
          {t("wt.confirm_updated")}
        </p>
      )}
      {preview.files.length > 0 && (
        <div className="flex max-h-[40dvh] min-w-0 flex-col gap-3 overflow-y-auto rounded-xl bg-code px-3 py-2.5">
          {[true, false].map((recorded) => {
            const group = preview.files.filter((file) => file.recorded === recorded);
            if (!group.length) return null;
            return (
              <fieldset key={String(recorded)} className="flex min-w-0 flex-col gap-1.5">
                <legend className="mb-1.5 text-xs font-medium text-muted-foreground">
                  {t(recorded ? "wt.confirm_recorded" : "wt.confirm_other")}
                </legend>
                {group.map(({ path, copy_id }, index) => {
                  const id = `${prefix}-${recorded}-${index}`;
                  return (
                    <label
                      key={path}
                      htmlFor={id}
                      className="flex min-w-0 items-center gap-2 has-disabled:text-text-tertiary"
                    >
                      <Checkbox
                        id={id}
                        checked={Boolean(copy_id) && selected.has(path)}
                        disabled={busy || !copy_id}
                        onCheckedChange={(checked) => {
                          const next = new Set(selected);
                          if (checked) next.add(path);
                          else next.delete(path);
                          setSelected(next);
                        }}
                      />
                      <span title={path} dir="rtl" className="truncate text-left font-mono text-xs">
                        <bdi>{path}</bdi>
                      </span>
                    </label>
                  );
                })}
              </fieldset>
            );
          })}
        </div>
      )}
      {preview.files.some((file) => !file.copy_id) && (
        <p className="text-xs text-muted-foreground">{t("wt.confirm_unavailable")}</p>
      )}
      <DialogFooter>
        <Button variant="ghost" disabled={busy} onClick={onCancel}>
          {t("common.cancel")}
        </Button>
        <Button
          disabled={busy || disabled}
          onClick={() => onConfirm({ revision: preview.revision, copy_ids: copyIds })}
        >
          {busy ? t("wt.creating") : t(copyIds.length ? "wt.copy_switch" : "wt.switch_only")}
        </Button>
      </DialogFooter>
    </>
  );
}
