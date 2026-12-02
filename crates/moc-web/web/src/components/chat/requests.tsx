// core 发来的工具授权反向请求，停在对话流末尾，处理完即消失。

import { ShieldAlertIcon } from "lucide-react";
import {
  Confirmation,
  ConfirmationActions,
  ConfirmationRequest,
} from "@/components/ai-elements/confirmation";
import { DiffFile } from "@/components/panels/diff-file";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { PermissionOption, PermissionRequestParams } from "@/protocol/types";
import { resolvePermission, useTranscript } from "@/store/transcript";

const OPTION_ORDER: Record<PermissionOption["kind"], number> = {
  reject_once: 0,
  allow_session: 1,
  allow_once: 2,
};

const OPTION_VARIANT: Record<PermissionOption["kind"], "default" | "outline" | "ghost"> = {
  allow_once: "default",
  allow_session: "outline",
  reject_once: "ghost",
};

const DANGEROUS_OPTION_VARIANT: Record<PermissionOption["kind"], "default" | "outline" | "ghost"> =
  {
    reject_once: "default",
    allow_once: "outline",
    allow_session: "ghost",
  };

export function PermissionCard({
  sessionId,
  request,
}: {
  sessionId: string;
  request: PermissionRequestParams;
}) {
  const t = useT();
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd);
  const dangerous = request.dangerous === true;
  const options = request.options.toSorted((a, b) => OPTION_ORDER[a.kind] - OPTION_ORDER[b.kind]);
  const variants = dangerous ? DANGEROUS_OPTION_VARIANT : OPTION_VARIANT;
  return (
    <Confirmation
      approval={{ id: request.request_id }}
      state="approval-requested"
      className="gap-0 overflow-hidden rounded-2xl border-border bg-card p-0 shadow-xs"
    >
      <ConfirmationRequest>
        <div className="flex items-start gap-3 px-4 pt-3.5 pb-3">
          <span
            className={cn(
              "mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-full",
              dangerous ? "bg-destructive/10 text-destructive" : "bg-muted text-muted-foreground",
            )}
          >
            <ShieldAlertIcon className="size-3.5" />
          </span>
          <div className="min-w-0 flex-1 space-y-1">
            <div className="break-words text-sm font-medium text-foreground">
              {request.title || t("req.tool_perm")}
            </div>
            <div className="flex flex-wrap items-center gap-1.5 text-xs text-text-tertiary">
              <span>{t("req.tool")}</span>
              <code className="rounded bg-muted px-1.5 py-px font-mono text-2xs text-muted-foreground">
                {request.tool_name}
              </code>
            </div>
          </div>
        </div>
        {request.body && (
          <pre className="mx-4 mb-3 max-h-56 overflow-auto rounded-lg bg-code px-3 py-2 font-mono text-xs leading-[19px] whitespace-pre-wrap [overflow-wrap:anywhere] text-muted-foreground ring-1 ring-inset ring-border-subtle">
            {request.body}
          </pre>
        )}
        {request.diff && request.diff.files.length > 0 && (
          <div className="mx-4 mb-3 space-y-2">
            {request.diff.files.map((file) => (
              <DiffFile key={file.path} file={file} cwd={cwd} maxHeight={280} />
            ))}
          </div>
        )}
      </ConfirmationRequest>
      <ConfirmationActions className="w-full flex-wrap justify-end gap-2 self-stretch border-t border-border-subtle px-4 py-2.5">
        {options.map((option) => (
          <Button
            key={option.id}
            size="sm"
            variant={variants[option.kind]}
            className={cn(
              "h-8",
              !dangerous && option.kind === "reject_once" && "text-muted-foreground",
              dangerous && option.kind === "allow_once" && "text-destructive",
              dangerous && option.kind === "allow_session" && "text-muted-foreground",
            )}
            onClick={() => resolvePermission(sessionId, request.request_id, option.id)}
          >
            {option.label}
          </Button>
        ))}
      </ConfirmationActions>
    </Confirmation>
  );
}
