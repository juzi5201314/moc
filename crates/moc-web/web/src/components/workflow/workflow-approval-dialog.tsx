// workflow 审批窗：ApprovalRequested 弹出；图 + role/ModelRef 模型选择 + 命令集
// + 参数/脚本全文 + 批准/拒绝。只读连接（无写租约）全部操作禁用。

import { AlertTriangleIcon, LayersIcon, TerminalIcon } from "lucide-react";
import { lazy, Suspense, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { CodeBlock } from "@/components/ai-elements/code-block";
import { FoldPanel, useFrozenValue } from "@/components/common/motion";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";
import { WorkflowModelSelect } from "@/components/workflow/workflow-model-select";
import { type MsgKey, useT } from "@/lib/i18n";
import type { WorkflowPlan, WorkflowPlanModelRef, WorkflowPlanRole } from "@/lib/workflow-graph";
import type { WorkflowApproval } from "@/protocol/types";
import { useTranscript } from "@/store/transcript";
import { workflowApprove } from "@/store/workflow";

// xyflow 整个子树经这里进首屏 chunk；图只在审批/面板打开时才需要。
const WorkflowGraph = lazy(() =>
  import("@/components/workflow/workflow-graph").then((module) => ({
    default: module.WorkflowGraph,
  })),
);

export type WorkflowApprovalDialogProps = {
  sessionId: string;
  approval: WorkflowApproval | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** 当前会话排队的审批总数（>1 时在标题栏展示队列计数）。 */
  queueCount?: number;
};

const KIND_LABEL: Record<WorkflowApproval["kind"], MsgKey> = {
  launch: "wfa.launch",
  amend: "wfa.amend",
  hole_fill: "wfa.hole_fill",
};

function hasNonEmptyArgs(args: unknown): boolean {
  if (args === undefined || args === null) return false;
  if (typeof args === "object" && !Array.isArray(args)) {
    return Object.keys(args as Record<string, unknown>).length > 0;
  }
  return true;
}

export function WorkflowApprovalDialog({
  sessionId,
  approval,
  open,
  onOpenChange,
  queueCount = 1,
}: WorkflowApprovalDialogProps) {
  const t = useT();
  const readOnly = useTranscript((s) => s.bySession[sessionId]?.readOnly ?? true);
  const [roleModels, setRoleModels] = useState<Record<string, string>>({});
  const [refMap, setRefMap] = useState<Record<string, string>>({});
  const [rejecting, setRejecting] = useState(false);
  const [feedback, setFeedback] = useState("");
  const [pending, setPending] = useState(false);

  // 切换到下一条审批请求时清空上一条的局部覆盖与拒绝反馈。
  const requestId = approval?.request_id ?? null;
  useEffect(() => {
    void requestId;
    setRoleModels({});
    setRefMap({});
    setRejecting(false);
    setFeedback("");
  }, [requestId]);

  const displayApproval = useFrozenValue(approval);
  const plan = displayApproval?.plan as WorkflowPlan | undefined;
  const phasesCount = plan?.phases?.length ?? 0;
  const roles = useMemo(() => (plan?.roles ?? []) as WorkflowPlanRole[], [plan]);
  const refs = useMemo(() => (plan?.model_refs ?? []) as WorkflowPlanModelRef[], [plan]);
  const commands = useMemo(
    () =>
      displayApproval?.kind === "hole_fill"
        ? (displayApproval.new_commands ?? [])
        : ((plan?.commands ?? []) as { command?: string }[])
            .map((c) => c.command ?? "")
            .filter(Boolean),
    [displayApproval, plan],
  );
  const formattedArgs = useMemo(() => {
    if (!displayApproval || !hasNonEmptyArgs(displayApproval.args)) return null;
    try {
      return JSON.stringify(displayApproval.args, null, 2);
    } catch {
      return String(displayApproval.args);
    }
  }, [displayApproval]);

  const decide = (approved: boolean) => {
    if (!approval) return;
    setPending(true);
    const decision = approved
      ? {
          action: "approve" as const,
          role_models: roleModels,
          model_ref_map: refMap,
        }
      : { action: "reject" as const, feedback: feedback.trim() || undefined };
    void workflowApprove(sessionId, approval.request_id, decision)
      .then(() => onOpenChange(false))
      .catch((error) =>
        toast.error(
          t("wfa.failed", { error: error instanceof Error ? error.message : String(error) }),
        ),
      )
      .finally(() => setPending(false));
  };

  const summaryParts: string[] = [];
  if (displayApproval) {
    summaryParts.push(displayApproval.run_id);
    if (phasesCount > 0) summaryParts.push(`${phasesCount} phase${phasesCount > 1 ? "s" : ""}`);
    if (roles.length > 0) summaryParts.push(`${roles.length} role${roles.length > 1 ? "s" : ""}`);
    if (commands.length > 0) {
      summaryParts.push(`${commands.length} cmd${commands.length > 1 ? "s" : ""}`);
    }
    if ((displayApproval.max_concurrency ?? 0) > 0) {
      summaryParts.push(`concurrency ≤ ${displayApproval.max_concurrency}`);
    }
  }

  return (
    <Dialog open={open && Boolean(approval)} onOpenChange={onOpenChange}>
      {displayApproval && (
        <DialogContent className="flex max-h-[90dvh] flex-col overflow-hidden sm:max-w-3xl">
          <DialogHeader className="shrink-0">
            <div className="flex flex-wrap items-center gap-2 pr-6">
              <DialogTitle>
                {t("wfa.title", { kind: t(KIND_LABEL[displayApproval.kind]) })}
              </DialogTitle>
              <Badge variant={displayApproval.kind === "hole_fill" ? "warn" : "secondary"}>
                {t(KIND_LABEL[displayApproval.kind])}
              </Badge>
              {queueCount > 1 && (
                <Badge variant="brand" className="tabular-nums">
                  1 / {queueCount}
                </Badge>
              )}
            </div>
            <DialogDescription className="font-mono text-xs tabular-nums">
              {summaryParts.join(" · ")}
            </DialogDescription>
          </DialogHeader>

          <div className="min-h-0 flex-1 space-y-4 overflow-y-auto pr-0.5">
            {readOnly && (
              <p className="flex items-center gap-2 rounded-lg bg-code px-3 py-2 text-xs text-muted-foreground">
                <AlertTriangleIcon className="size-3.5 shrink-0 text-warn" />
                <span>{t("wfa.read_only_note")}</span>
              </p>
            )}

            {displayApproval.kind === "amend" && (
              <p className="flex items-center gap-2 rounded-lg bg-code px-3 py-2 text-xs text-muted-foreground">
                <LayersIcon className="size-3.5 shrink-0 text-brand" />
                <span>{t("wfa.amend_note")}</span>
              </p>
            )}

            {displayApproval.kind === "hole_fill" && (
              <p className="flex items-center gap-2 rounded-lg bg-code px-3 py-2 text-xs text-muted-foreground">
                <AlertTriangleIcon className="size-3.5 shrink-0 text-warn" />
                <span>{t("wfa.hole_fill_note")}</span>
              </p>
            )}

            {phasesCount > 0 && (
              <div className="h-[248px]">
                <Suspense
                  fallback={
                    <div className="grid h-full place-items-center rounded-xl bg-widget-stage text-ui text-muted-foreground ring-1 ring-inset ring-border-subtle">
                      …
                    </div>
                  }
                >
                  <WorkflowGraph plan={plan} />
                </Suspense>
              </div>
            )}

            {commands.length > 0 && (
              <section className="rounded-xl bg-warn/8 px-3.5 py-3 ring-1 ring-inset ring-warn/25">
                <div className="flex items-center gap-2 text-xs font-medium text-foreground">
                  <TerminalIcon className="size-3.5 shrink-0 text-warn" />
                  <span>
                    {displayApproval.kind === "hole_fill"
                      ? t("wfa.new_commands")
                      : t("wfa.commands")}
                  </span>
                </div>
                <div className="mt-2 flex flex-wrap gap-1.5">
                  {commands.map((command) => (
                    <code
                      key={command}
                      className="rounded-md bg-card px-2 py-0.5 font-mono text-xs text-foreground ring-1 ring-inset ring-border-subtle"
                    >
                      {command}
                    </code>
                  ))}
                </div>
              </section>
            )}

            {(roles.length > 0 || refs.length > 0) && (
              <section className="space-y-3">
                {roles.length > 0 && (
                  <div className="space-y-1.5">
                    <div className="text-xs font-medium text-muted-foreground">
                      {t("wfr.roles")}
                    </div>
                    <div className="divide-y divide-border-subtle rounded-xl bg-code/70 ring-1 ring-inset ring-border-subtle">
                      {roles.map((role) => {
                        const id = role.role_id ?? "";
                        const label = role.name_pattern ?? id;
                        return (
                          <div
                            key={id}
                            className="flex items-center justify-between gap-3 px-3 py-2.5"
                          >
                            <div className="min-w-0 flex-1 space-y-0.5">
                              <div className="flex items-center gap-1.5 text-ui font-medium text-foreground">
                                <span className="truncate">{label}</span>
                                {role.fan_out && <Badge variant="secondary">×N</Badge>}
                              </div>
                              {role.persona_excerpt && (
                                <p className="line-clamp-2 text-xs text-text-tertiary">
                                  {role.persona_excerpt}
                                </p>
                              )}
                            </div>
                            <div className="w-[220px] shrink-0">
                              <WorkflowModelSelect
                                value={
                                  roleModels[id] ?? displayApproval.defaults.role_models?.[id] ?? ""
                                }
                                disabled={readOnly || pending}
                                ariaLabel={label}
                                onSelect={(selector) =>
                                  setRoleModels((prev) => ({ ...prev, [id]: selector }))
                                }
                              />
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}

                {refs.length > 0 && (
                  <div className="space-y-1.5">
                    <div className="text-xs font-medium text-muted-foreground">
                      {t("wfa.remap")}
                    </div>
                    <div className="divide-y divide-border-subtle rounded-xl bg-code/70 ring-1 ring-inset ring-border-subtle">
                      {refs.map((ref) => {
                        const id = ref.ref_id ?? "";
                        const refTitle = ref.model_id ? `model("${ref.model_id}")` : `model(${id})`;
                        return (
                          <div
                            key={id}
                            className="flex items-center justify-between gap-3 px-3 py-2"
                          >
                            <div className="min-w-0 flex-1">
                              <span className="truncate font-mono text-xs text-foreground">
                                {refTitle}
                              </span>
                              {ref.model_id && (
                                <span className="ml-2 text-2xs text-text-tertiary">{id}</span>
                              )}
                            </div>
                            <div className="w-[220px] shrink-0">
                              <WorkflowModelSelect
                                value={
                                  refMap[id] ?? displayApproval.defaults.model_ref_map?.[id] ?? ""
                                }
                                disabled={readOnly || pending}
                                ariaLabel={refTitle}
                                onSelect={(selector) =>
                                  setRefMap((prev) => ({ ...prev, [id]: selector }))
                                }
                              />
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                )}
              </section>
            )}

            {formattedArgs && (
              <section className="space-y-1.5">
                <div className="text-xs font-medium text-muted-foreground">{t("wfa.args")}</div>
                <pre className="overflow-x-auto rounded-xl bg-code px-3 py-2 font-mono text-xs text-foreground ring-1 ring-inset ring-border-subtle">
                  {formattedArgs}
                </pre>
              </section>
            )}

            {displayApproval.script && (
              <section className="space-y-1.5">
                <div className="text-xs font-medium text-muted-foreground">
                  {displayApproval.kind === "hole_fill" ? t("wfa.hole_body") : t("wfa.script")}
                </div>
                <CodeBlock
                  code={displayApproval.script}
                  language="ts"
                  className="min-w-0 [&_pre]:whitespace-pre-wrap [&_pre]:[overflow-wrap:anywhere]"
                />
              </section>
            )}

            <FoldPanel open={rejecting}>
              <Textarea
                value={feedback}
                onChange={(event) => setFeedback(event.target.value)}
                placeholder={t("wfa.reject_ph")}
                rows={3}
                disabled={readOnly || pending}
              />
            </FoldPanel>
          </div>

          <DialogFooter className="shrink-0">
            {rejecting ? (
              <>
                <Button variant="ghost" onClick={() => setRejecting(false)} disabled={pending}>
                  {t("common.cancel")}
                </Button>
                <Button
                  variant="destructive"
                  onClick={() => decide(false)}
                  disabled={readOnly || pending}
                >
                  {t("wfa.confirm_reject")}
                </Button>
              </>
            ) : (
              <>
                <Button
                  variant="ghost"
                  onClick={() => setRejecting(true)}
                  disabled={readOnly || pending}
                >
                  {t("wfa.reject")}
                </Button>
                <Button onClick={() => decide(true)} disabled={readOnly || pending}>
                  {t("wfa.approve")}
                </Button>
              </>
            )}
          </DialogFooter>
        </DialogContent>
      )}
    </Dialog>
  );
}
