// 计划审阅内联批注组件：就地展开的批注编辑器、批注卡片与建议代码块。
// 遵循 DESIGN.md：无投影发丝内环、rounded-xl bg-code、静态聚焦态、精炼操作行。

import { PencilIcon, PlusIcon, Trash2Icon, XIcon } from "lucide-react";
import { useEffect, useRef } from "react";
import { IconButton } from "@/components/common/icon-button";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { useT } from "@/lib/i18n";
import { appendSuggestion, formatLineRange, splitSuggestion } from "@/lib/plan-annotation";
import { cn } from "@/lib/utils";
import type { PlanAnnotation } from "@/protocol/types";
import type { PlanDraftEditor } from "@/store/plan-review";

/** 内联批注编辑器：锚定在目标段落或源码行正下方，支持 ⌘/Ctrl+Enter 保存与 Esc 关闭。 */
export function InlineAnnotationEditor({
  editor,
  sourceSlice,
  error,
  onChangeBody,
  onSave,
  onCancel,
}: {
  editor: PlanDraftEditor;
  sourceSlice: string;
  error: string | null;
  onChangeBody: (body: string) => void;
  onSave: () => void;
  onCancel: () => void;
}) {
  const t = useT();
  const bodyRef = useRef<HTMLTextAreaElement | null>(null);
  const hostRef = useRef<HTMLDivElement | null>(null);

  // 每次新建或切换目标行范围时重聚焦输入框，并温和滚动至可视区。
  // biome-ignore lint/correctness/useExhaustiveDependencies: nonce 变更代表用户主动打开或切换到新批注锚点
  useEffect(() => {
    const textarea = bodyRef.current;
    if (textarea) {
      textarea.focus();
      const len = textarea.value.length;
      textarea.setSelectionRange(len, len);
    }
    const host = hostRef.current;
    if (host && typeof host.scrollIntoView === "function") {
      host.scrollIntoView({ block: "nearest", behavior: "smooth" });
    }
  }, [editor.nonce]);

  const insertSuggestion = () => {
    const next = appendSuggestion(editor.body, sourceSlice);
    onChangeBody(next);
    // 把光标定位到 suggestion 围栏内容区，方便直接改写替换文本。
    requestAnimationFrame(() => {
      const textarea = bodyRef.current;
      if (!textarea) return;
      textarea.focus();
      const marker = "```suggestion\n";
      const start = next.indexOf(marker);
      if (start >= 0) {
        const contentStart = start + marker.length;
        const contentEnd = next.indexOf("\n```", contentStart);
        if (contentEnd >= contentStart) {
          textarea.setSelectionRange(contentStart, contentEnd);
        }
      }
    });
  };

  return (
    <div
      ref={hostRef}
      data-plan-inline-slot="editor"
      className="my-2.5 space-y-2.5 rounded-xl bg-code p-3 font-sans text-ui ring-1 ring-inset ring-border-subtle"
    >
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <span className="font-mono text-2xs tabular-nums text-brand">
            {formatLineRange(editor.startLine, editor.endLine)}
          </span>
          {editor.id && <span className="text-xs text-text-tertiary">{t("pr.edit")}</span>}
        </div>
        <IconButton size="xs" label={t("pr.close_editor")} onClick={onCancel}>
          <XIcon />
        </IconButton>
      </div>

      {editor.quote.trim().length > 0 && (
        <blockquote className="m-0 max-h-20 overflow-auto border-l-2 border-border-strong pl-2.5 text-xs leading-relaxed whitespace-pre-wrap text-muted-foreground">
          {editor.quote}
        </blockquote>
      )}

      <Textarea
        ref={bodyRef}
        value={editor.body}
        onChange={(event) => onChangeBody(event.target.value)}
        onKeyDown={(event) => {
          if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
            event.preventDefault();
            onSave();
          } else if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onCancel();
          }
        }}
        rows={3}
        placeholder={t("pr.body_ph")}
        aria-invalid={error ? true : undefined}
        className="min-h-20 resize-y bg-background text-ui hover:bg-background focus-visible:bg-background"
      />

      {error && <p className="text-xs text-destructive">{error}</p>}

      <div className="flex items-center justify-between gap-2">
        <Button
          size="xs"
          variant="ghost"
          className="text-muted-foreground"
          onClick={insertSuggestion}
        >
          <PlusIcon />
          {t("pr.insert_suggestion")}
        </Button>
        <div className="flex items-center gap-1.5">
          <Button size="xs" variant="ghost" onClick={onCancel}>
            {t("common.cancel")}
          </Button>
          <Button size="xs" onClick={onSave}>
            {t("pr.save")}
          </Button>
        </div>
      </div>
    </div>
  );
}

/** 单条批注卡片：区分本地草稿（可编辑/删除）与已提交历史批注（只读）。 */
export function InlineAnnotationCard({
  annotation,
  submitted = false,
  highlighted = false,
  onEdit,
  onRemove,
  onJump,
}: {
  annotation: PlanAnnotation;
  submitted?: boolean;
  highlighted?: boolean;
  onEdit?: () => void;
  onRemove?: () => void;
  onJump?: () => void;
}) {
  const t = useT();
  return (
    <div
      data-plan-inline-slot="card"
      data-annotation-id={annotation.id}
      className={cn(
        "group/note my-2 rounded-xl bg-code px-3 py-2.5 font-sans text-ui ring-1 ring-inset ring-border-subtle transition-colors",
        highlighted && "bg-accent",
      )}
    >
      <div className="flex h-5 items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          {onJump ? (
            <button
              type="button"
              onClick={onJump}
              title={t("pr.jump_note")}
              className={cn(
                "font-mono text-2xs tabular-nums transition-colors hover:underline",
                submitted ? "text-text-tertiary" : "text-brand",
              )}
            >
              {formatLineRange(annotation.start_line, annotation.end_line)}
            </button>
          ) : (
            <span
              className={cn(
                "font-mono text-2xs tabular-nums",
                submitted ? "text-text-tertiary" : "text-brand",
              )}
            >
              {formatLineRange(annotation.start_line, annotation.end_line)}
            </span>
          )}
          {submitted && <Badge variant="secondary">{t("pr.submitted_badge")}</Badge>}
        </div>
        {(onEdit || onRemove) && (
          <div className="-mr-1 flex items-center gap-0.5 opacity-100 transition-opacity sm:opacity-0 sm:group-hover/note:opacity-100 sm:group-focus-within/note:opacity-100">
            {onEdit && (
              <IconButton size="xs" label={t("pr.edit")} onClick={onEdit}>
                <PencilIcon className="size-3" />
              </IconButton>
            )}
            {onRemove && (
              <IconButton size="xs" label={t("pr.remove")} onClick={onRemove}>
                <Trash2Icon className="size-3" />
              </IconButton>
            )}
          </div>
        )}
      </div>

      <AnnotationBody body={annotation.body} className="mt-1 text-ui leading-relaxed" />
    </div>
  );
}

export function AnnotationBody({ body, className }: { body: string; className?: string }) {
  const t = useT();
  const parsed = splitSuggestion(body);
  return (
    <div className={cn("[overflow-wrap:anywhere] text-foreground", className)}>
      {(parsed?.note || !parsed) && (
        <p className="whitespace-pre-wrap">{parsed ? parsed.note : body}</p>
      )}

      {parsed && (
        <div className="mt-2 overflow-hidden rounded-lg bg-diff-insert first:mt-0">
          <div className="px-2.5 pt-1.5 text-2xs font-medium text-diff-add-fg">
            {t("pr.suggestion_label")}
          </div>
          <pre className="overflow-x-auto px-2.5 pt-0.5 pb-2 font-mono text-mono leading-relaxed whitespace-pre-wrap text-foreground">
            {parsed.suggestion}
          </pre>
        </div>
      )}
    </div>
  );
}
