// core 发来的反向请求：工具授权与结构化提问。两者都停在对话流末尾，处理完即消失。

import { CheckIcon, ShieldAlertIcon, SparklesIcon } from "lucide-react";
import { useState } from "react";
import {
  Confirmation,
  ConfirmationActions,
  ConfirmationRequest,
} from "@/components/ai-elements/confirmation";
import { Question, QuestionInput, type QuestionValue } from "@/components/ai-elements/question";
import { DiffFile } from "@/components/panels/diff-file";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { AskParams, PermissionOption, PermissionRequestParams } from "@/protocol/types";
import { resolveAsk, resolvePermission, useTranscript } from "@/store/transcript";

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

const EMPTY_ANSWER: QuestionValue = { selectedValues: [], text: "" };

export function AskCard({ sessionId, request }: { sessionId: string; request: AskParams }) {
  const t = useT();
  const [answers, setAnswers] = useState<Record<string, QuestionValue>>({});
  const answered = (id: string) => {
    const value = answers[id] ?? EMPTY_ANSWER;
    return value.selectedValues.length > 0 || value.text.trim().length > 0;
  };
  const complete = request.questions.every((question) => answered(question.id));

  const submit = () =>
    resolveAsk(sessionId, request.request_id, {
      answers: request.questions.map((question) => {
        const value = answers[question.id] ?? EMPTY_ANSWER;
        const custom = value.text.trim();
        return {
          id: question.id,
          selected: [...value.selectedValues],
          ...(custom ? { custom } : {}),
        };
      }),
    });

  return (
    <Card className="gap-0 overflow-hidden rounded-2xl border-border py-0 shadow-xs">
      <div className="flex items-center gap-2 border-b border-border-subtle px-4 py-2.5 text-ui font-medium">
        <span className="flex size-7 shrink-0 items-center justify-center rounded-full bg-muted text-muted-foreground">
          <SparklesIcon className="size-3.5" />
        </span>
        {t("req.need_answer")}
        {request.questions.length > 1 && (
          <span className="text-xs font-normal text-text-tertiary">
            {t("req.count", { n: request.questions.length })}
          </span>
        )}
      </div>
      <div className="divide-y divide-border-subtle">
        {request.questions.map((question, questionIndex) => {
          const value = answers[question.id] ?? EMPTY_ANSWER;
          const selected = question.options.find((option) =>
            value.selectedValues.includes(option.label),
          );
          return (
            <Question
              key={question.id}
              value={value}
              selectionMode={question.multi ? "multiple" : "single"}
              onValueChange={(next) => setAnswers((state) => ({ ...state, [question.id]: next }))}
              onSubmit={() => {
                if (complete) submit();
              }}
              className="space-y-2.5 rounded-none border-0 bg-transparent px-4 py-3.5"
            >
              <div className="space-y-1">
                {question.header && (
                  <span className="inline-block rounded bg-muted px-1.5 py-px text-2xs font-medium text-muted-foreground">
                    {question.header}
                  </span>
                )}
                <p className="text-sm leading-6 font-medium text-foreground">{question.question}</p>
                {question.multi && <p className="text-xs text-text-tertiary">{t("req.multi")}</p>}
              </div>
              {question.options.length > 0 && (
                <div className="grid gap-1.5">
                  {question.options.map((option, index) => {
                    const isSelected = value.selectedValues.includes(option.label);
                    const recommended = question.recommended?.includes(index);
                    return (
                      <button
                        key={option.label}
                        type="button"
                        aria-pressed={isSelected}
                        onClick={() => {
                          const current = value.selectedValues;
                          const next = question.multi
                            ? isSelected
                              ? current.filter((item) => item !== option.label)
                              : [...current, option.label]
                            : isSelected
                              ? []
                              : [option.label];
                          setAnswers((state) => ({
                            ...state,
                            [question.id]: { ...value, selectedValues: next },
                          }));
                        }}
                        className={cn(
                          "flex w-full items-start gap-3 rounded-lg border px-3 py-2 text-left transition-colors",
                          isSelected
                            ? "border-brand/50 bg-brand/6"
                            : "border-border hover:border-border-strong hover:bg-surface-hover",
                        )}
                      >
                        <span
                          className={cn(
                            "mt-[3px] flex size-4 shrink-0 items-center justify-center border transition-colors",
                            question.multi ? "rounded-[5px]" : "rounded-full",
                            isSelected
                              ? "border-brand bg-brand text-brand-foreground"
                              : "border-border-strong",
                          )}
                        >
                          {isSelected && <CheckIcon className="size-3" strokeWidth={3} />}
                        </span>
                        <span className="min-w-0 flex-1">
                          <span className="flex items-center gap-2 text-sm font-medium text-foreground">
                            <span className="text-text-tertiary tabular-nums">{index + 1}.</span>
                            {option.label}
                            {recommended && <Badge variant="brand">{t("req.recommended")}</Badge>}
                          </span>
                          {option.description && (
                            <span className="mt-0.5 block text-xs leading-5 text-muted-foreground">
                              {option.description}
                            </span>
                          )}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
              {selected?.preview && (
                <pre className="max-h-48 overflow-auto rounded-lg bg-code px-3 py-2 font-mono text-xs leading-5 whitespace-pre-wrap text-muted-foreground ring-1 ring-inset ring-border-subtle">
                  {selected.preview}
                </pre>
              )}
              <QuestionInput
                placeholder={question.options.length > 0 ? t("req.other") : t("req.placeholder")}
                rows={question.options.length > 0 ? 1 : 3}
                className="min-h-0 resize-none rounded-lg text-ui"
                aria-label={t("req.notes", { n: questionIndex + 1 })}
              />
            </Question>
          );
        })}
      </div>
      <div className="flex flex-wrap items-center justify-end gap-2 border-t border-border-subtle px-4 py-2.5">
        <Button
          size="sm"
          variant="ghost"
          className="h-8 text-muted-foreground"
          onClick={() => resolveAsk(sessionId, request.request_id, { answers: [] })}
        >
          {t("req.skip")}
        </Button>
        <Button size="sm" className="h-8" disabled={!complete} onClick={submit}>
          {t("req.submit")}
        </Button>
      </div>
    </Card>
  );
}
