import { ChevronRightIcon } from "lucide-react";
import { useThreadRowState } from "@/components/chat/thread-window";
import { FoldPanel } from "@/components/common/motion";
import { AnnotationBody } from "@/components/plan/plan-annotation-thread";
import { useT } from "@/lib/i18n";
import type { FeedbackNote, PlanFeedback } from "@/lib/plan-feedback";
import { cn } from "@/lib/utils";

export const PREVIEW_NOTES = 3;

export function PlanFeedbackBody({
  feedback,
  messageId,
  collapsed,
}: {
  feedback: PlanFeedback;
  messageId: string;
  collapsed: boolean;
}) {
  const notes = collapsed ? feedback.notes.slice(0, PREVIEW_NOTES) : feedback.notes;
  return (
    <div className="flex min-w-0 flex-col gap-3 py-0.5">
      {notes.map((note, index) => (
        <FeedbackRow
          key={note.id}
          messageId={messageId}
          note={note}
          plan={index === 0 ? feedback : undefined}
          collapsed={collapsed}
        />
      ))}
    </div>
  );
}

function FeedbackRow({
  messageId,
  note,
  plan,
  collapsed,
}: {
  messageId: string;
  note: FeedbackNote;
  plan?: PlanFeedback;
  collapsed: boolean;
}) {
  const t = useT();
  const [open, setOpen] = useThreadRowState<boolean>(`quote:${messageId}:${note.id}`, false);
  return (
    <div>
      <div className="mb-0.5 flex items-center gap-1.5 text-xs text-muted-foreground tabular-nums">
        {plan && (
          <>
            <span title={plan.title}>
              {t("tm.plan")} v{plan.version}
            </span>
            <span aria-hidden="true">·</span>
          </>
        )}
        {note.quote ? (
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
            className="inline-flex items-center gap-0.5 rounded-sm transition-colors hover:text-foreground focus-visible:bg-accent"
          >
            {note.range}
            <ChevronRightIcon
              className={cn("size-3.5 motion-safe:transition-transform", open && "rotate-90")}
            />
          </button>
        ) : (
          (note.range ?? t("pr.overall_label"))
        )}
      </div>
      <FoldPanel open={open}>
        <blockquote className="my-1 max-h-40 overflow-y-auto border-l-2 border-border pl-2 text-ui whitespace-pre-wrap text-muted-foreground [overflow-wrap:anywhere]">
          {note.quote}
        </blockquote>
      </FoldPanel>
      <AnnotationBody
        body={note.body}
        className={cn(collapsed && "max-h-[280px] overflow-hidden")}
      />
    </div>
  );
}
