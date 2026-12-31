// 同一段落共用一个批注区，编辑器原位替换对应行。
import { PencilIcon, PlusIcon, Trash2Icon } from "lucide-react";
import { useEffect, useRef } from "react";
import { IconButton } from "@/components/common/icon-button";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { useT } from "@/lib/i18n";
import { type ColoredNote, formatLineRange, splitSuggestion } from "@/lib/plan-annotation";
import { cn } from "@/lib/utils";
import type { PlanAnnotation } from "@/protocol/types";
import type { PlanDraftEditor } from "@/store/plan-review";
import { noteStyle } from "./plan-note-marks";

type EditorProps = {
  editor: PlanDraftEditor;
  error: string | null;
  onChangeBody: (body: string) => void;
  onSave: () => void;
  onCancel: () => void;
};

function InlineAnnotationEditor({ editor, error, onChangeBody, onSave, onCancel }: EditorProps) {
  const t = useT();
  const bodyRef = useRef<HTMLTextAreaElement | null>(null);
  const hostRef = useRef<HTMLDivElement | null>(null);

  // 切换锚点时聚焦到草稿末尾，确保保存按钮可见。
  // biome-ignore lint/correctness/useExhaustiveDependencies: nonce 变更代表用户主动打开或切换到新批注锚点
  useEffect(() => {
    const textarea = bodyRef.current;
    if (textarea) {
      textarea.focus();
      const len = textarea.value.length;
      textarea.setSelectionRange(len, len);
    }
    hostRef.current?.scrollIntoView?.({ block: "nearest" });
  }, [editor.nonce]);

  return (
    <div
      ref={hostRef}
      data-plan-inline-slot="editor"
      className="flex min-w-0 flex-1 flex-col gap-1.5"
    >
      <Textarea
        ref={bodyRef}
        value={editor.body}
        onChange={(event) => onChangeBody(event.target.value)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
            event.preventDefault();
            onSave();
          } else if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onCancel();
          }
        }}
        rows={2}
        aria-label={t("pr.body_ph")}
        placeholder={t("pr.body_ph")}
        aria-invalid={error ? true : undefined}
        className="max-h-64 min-h-11 resize-none bg-transparent p-0 leading-relaxed hover:bg-transparent focus-visible:bg-transparent"
      />

      {error && <p className="text-xs text-destructive">{error}</p>}

      <div className="flex items-center justify-end gap-1.5">
        <Button size="xs" variant="ghost" onClick={onCancel}>
          {t("common.cancel")}
        </Button>
        <Button size="xs" onClick={onSave}>
          {t("pr.save")}
        </Button>
      </div>
    </div>
  );
}

export type ThreadInteraction = {
  activeId?: string;
  hover: (id?: string) => void;
  select: (id: string) => void;
  add?: () => void;
};

type ThreadProps = Omit<EditorProps, "editor"> & {
  notes: ColoredNote[];
  interaction?: ThreadInteraction;
  editor: PlanDraftEditor | null;
  highlightedId: string | null;
  onEdit?: (item: PlanAnnotation) => void;
  onRemove: (id: string) => void;
};

export function AnnotationThread({
  notes,
  interaction,
  editor,
  highlightedId,
  onEdit,
  onRemove,
  ...editorProps
}: ThreadProps) {
  const t = useT();
  return (
    <div
      data-plan-inline-slot="thread"
      className="my-2 divide-y divide-border-subtle overflow-hidden rounded-xl bg-code font-sans text-ui"
    >
      {notes.map((note) => {
        const editing = editor?.id === note.id;
        const active = (interaction?.activeId ?? highlightedId) === note.id;
        const label = note.quote || formatLineRange(note.start_line, note.end_line);
        return (
          <div
            key={note.id}
            data-annotation-id={note.id}
            data-active={active ? "" : undefined}
            style={noteStyle(note.color)}
            className="moc-note-row group/note flex items-start gap-2 px-2.5 py-2"
            onPointerEnter={() => interaction?.hover(note.id)}
            onPointerLeave={() => interaction?.hover()}
            onFocusCapture={() => interaction?.hover(note.id)}
            onBlurCapture={() => interaction?.hover()}
          >
            {interaction ? (
              <button
                type="button"
                className="moc-note-number"
                title={label}
                aria-label={`${note.number} · ${label}`}
                onClick={() => interaction.select(note.id)}
              >
                {note.number}
              </button>
            ) : (
              <span
                className="shrink-0 font-mono text-2xs leading-5 text-muted-foreground"
                title={label}
              >
                {formatLineRange(note.start_line, note.end_line)}
              </span>
            )}
            {editing ? (
              <InlineAnnotationEditor editor={editor} {...editorProps} />
            ) : (
              <>
                <AnnotationBody body={note.body} className="min-w-0 flex-1 leading-relaxed" />
                {note.submitted && <Badge variant="secondary">{t("pr.submitted_badge")}</Badge>}
                <div className="-my-0.5 -mr-1 flex shrink-0 items-center opacity-100 transition-opacity [@media(hover:hover)]:opacity-0 group-hover/note:opacity-100 group-focus-within/note:opacity-100">
                  {!note.submitted && onEdit && (
                    <>
                      <IconButton size="xs" label={t("pr.edit")} onClick={() => onEdit(note)}>
                        <PencilIcon />
                      </IconButton>
                      <IconButton
                        size="xs"
                        label={t("pr.remove")}
                        onClick={() => onRemove(note.id)}
                      >
                        <Trash2Icon />
                      </IconButton>
                    </>
                  )}
                  {interaction?.add && note.number === notes.length && (
                    <IconButton size="xs" label={t("pr.annotate")} onClick={interaction.add}>
                      <PlusIcon />
                    </IconButton>
                  )}
                </div>
              </>
            )}
          </div>
        );
      })}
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
