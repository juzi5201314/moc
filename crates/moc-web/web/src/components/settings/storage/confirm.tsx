import { useId, useState } from "react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogTitle,
} from "@/components/ui/dialog";
import { formatBytes } from "@/lib/format";
import { useT } from "@/lib/i18n";
import type { SessionStorage, StorageGroup, StorageKind, StorageReport } from "@/protocol/types";
import type { Request } from "./list";
import { available, bytes, summarize, total } from "./model";

export type Operation =
  | { type: "clean"; groups: StorageGroup[] }
  | { type: "delete"; items: SessionStorage[] }
  | { type: "protect"; item: SessionStorage };
const kinds: StorageKind[] = ["outputs", "logs", "downloads", "staging"];

export function Confirmation({
  request,
  report,
  cancel,
  apply,
}: {
  request: Exclude<Request, { type: "protect" }>;
  report: StorageReport;
  cancel: () => void;
  apply: (op: Operation) => void;
}) {
  const t = useT();
  const deleting = request.type === "delete";
  const [agreed, setAgreed] = useState(false);
  const id = useId();
  const [enabled, setEnabled] = useState(new Set(kinds));
  const items = request.items.filter(available);
  const selected = items
    .map((item) => ({ item, groups: item.cleanup.filter((g) => enabled.has(g.kind)) }))
    .filter((row) => deleting || row.groups.length);
  const groups = selected.flatMap((row) => row.groups);
  const amount = bytes(groups);
  const remaining = summarize(report.sessions).total - amount;
  return (
    <Dialog
      open
      onOpenChange={(v) => {
        if (!v) cancel();
      }}
    >
      <DialogContent className="max-h-[90dvh] overflow-y-auto text-ui tabular-nums">
        <DialogTitle>
          {deleting ? t("storage.remove_title", { n: items.length }) : t("storage.review")}
        </DialogTitle>
        <DialogDescription>
          {t(deleting ? "storage.remove_desc" : "storage.hint")}
        </DialogDescription>
        {!deleting && (
          <fieldset className="flex flex-col divide-y divide-border-subtle">
            {kinds.map((kind) => {
              const matches = items.flatMap((item) => item.cleanup.filter((g) => g.kind === kind));
              if (!matches.length) return null;
              const days =
                kind === "logs" ? report.logs_days : kind === "staging" ? 1 : report.artifacts_days;
              return (
                <label
                  key={kind}
                  htmlFor={`${id}-${kind}`}
                  className="flex cursor-pointer items-center gap-3 py-2"
                >
                  <Checkbox
                    id={`${id}-${kind}`}
                    aria-label={t(`storage.${kind}`)}
                    checked={enabled.has(kind)}
                    onCheckedChange={(checked) => {
                      const next = new Set(enabled);
                      if (checked) next.add(kind);
                      else next.delete(kind);
                      setEnabled(next);
                    }}
                  />
                  <span className="flex-1">
                    {t(`storage.${kind}`)}
                    <span className="block text-xs text-muted-foreground">
                      {t("storage.rule", { n: matches.reduce((sum, g) => sum + g.count, 0), days })}
                    </span>
                  </span>
                  {formatBytes(bytes(matches))}
                </label>
              );
            })}
          </fieldset>
        )}
        <div className="rounded-xl bg-code p-3 text-xs">
          <p className="mb-1 font-medium">{t("storage.scope", { n: selected.length })}</p>
          <div className="max-h-40 overflow-y-auto overscroll-contain">
            {selected.map(({ item, groups }) => (
              <div key={item.id} className="flex items-center justify-between gap-3 py-1.5">
                <div className="min-w-0">
                  <div className="truncate" title={item.title}>
                    {item.title || t("session.new_title")}
                  </div>
                  <div className="truncate text-text-tertiary" title={item.cwd}>
                    {item.cwd}
                  </div>
                </div>
                <span className="shrink-0">
                  {formatBytes(deleting ? total(item) : bytes(groups))}
                </span>
              </div>
            ))}
          </div>
        </div>
        {deleting ? (
          <label htmlFor={id} className="flex items-center gap-2">
            <Checkbox id={id} checked={agreed} onCheckedChange={(v) => setAgreed(v === true)} />
            {t("storage.ack")}
          </label>
        ) : (
          <p className="text-xs text-muted-foreground">
            {t("storage.after", { bytes: formatBytes(remaining) })}
          </p>
        )}
        <DialogFooter>
          <Button variant="ghost" onClick={cancel}>
            {t("common.cancel")}
          </Button>
          {deleting ? (
            <Button
              variant="destructive"
              disabled={!agreed || !items.length}
              onClick={() => apply({ type: "delete", items })}
            >
              {t("storage.remove")}
            </Button>
          ) : (
            <Button
              variant="destructive"
              disabled={!groups.length}
              onClick={() => apply({ type: "clean", groups })}
            >
              {t("storage.confirm", { bytes: formatBytes(amount) })}
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
