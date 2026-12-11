// 顶栏 workflow 模式徽标：进入后常驻（与 plan chip 同为品牌淡底），点开看状态并可退出。

import { WorkflowIcon } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { useShallow } from "zustand/react/shallow";
import { badgeVariants } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { openWorkflowRunsTab } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { selectWorkflowBadges, useWorkflow, workflowActivate } from "@/store/workflow";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function WorkflowModeBadge({ sessionId }: { sessionId: string }) {
  const t = useT();
  const active = useTranscript((state) =>
    Boolean(state.bySession[sessionId]?.info.workflow_active),
  );
  const readOnly = useTranscript((state) => Boolean(state.bySession[sessionId]?.readOnly));
  const badges = useWorkflow(useShallow((state) => selectWorkflowBadges(state, sessionId)));
  const [open, setOpen] = useState(false);
  const [leaving, setLeaving] = useState(false);
  if (!active) return null;

  // 有活跃 run 或待审批时 core 会拒绝退出；这里提前禁用并说明原因。
  const busy = badges.runs > 0 || badges.approvals > 0;
  const leave = async () => {
    setLeaving(true);
    try {
      await workflowActivate(sessionId, false);
      setOpen(false);
      toast(t("wfm.left"));
    } catch (error) {
      toast.error(t("wfm.leave_failed", { error: errorText(error) }));
    } finally {
      setLeaving(false);
    }
  };

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          title={t("wfm.title")}
          className={cn(badgeVariants({ variant: "brand" }), "cursor-pointer hover:bg-brand/15")}
        >
          <WorkflowIcon />
          workflow
          {badges.runs > 0 && <span className="tabular-nums">· {badges.runs}</span>}
        </button>
      </PopoverTrigger>
      <PopoverContent side="bottom" align="start" sideOffset={6} className="w-72 p-3">
        <div className="text-ui font-medium text-foreground">{t("wfm.title")}</div>
        <p className="mt-1 text-xs leading-5 text-muted-foreground">{t("wfm.desc")}</p>
        <p className="mt-2 text-xs text-muted-foreground">
          {badges.runs > 0 || badges.approvals > 0
            ? t("wfm.status_busy", { runs: badges.runs, approvals: badges.approvals })
            : t("wfm.status_idle")}
        </p>
        <div className="mt-3 flex items-center justify-end gap-1.5">
          <Button
            variant="ghost"
            size="sm"
            className="h-7 text-xs"
            onClick={() => {
              setOpen(false);
              openWorkflowRunsTab(sessionId);
            }}
          >
            {t("wfm.runs")}
          </Button>
          <Button
            variant="secondary"
            size="sm"
            className="h-7 text-xs"
            disabled={busy || leaving || readOnly}
            title={busy ? t("wfm.leave_blocked") : undefined}
            onClick={() => void leave()}
          >
            {t("wfm.leave")}
          </Button>
        </div>
        {busy && <p className="mt-2 text-2xs text-text-tertiary">{t("wfm.leave_blocked")}</p>}
      </PopoverContent>
    </Popover>
  );
}
