// 一个阅读区共用一条选区浮条，Plan 的行号与批注动作也放在这里。
import { MessageSquarePlusIcon } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import {
  formatLineRange,
  type PlanLineRange,
  selectionDetails,
  selectionQuote,
} from "@/lib/plan-annotation";
import { useAsk } from "@/store/ask";
import { useBtw } from "@/store/btw";
import { useComposer } from "@/store/composer";
import { usePanel } from "@/store/panel";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { requestComposerFocus, useUi } from "@/store/ui";
import { copyReadingText } from "./markdown-blocks";
import type { ReadingArea } from "./markdown-reader";

type Props = {
  area: ReadingArea;
  sessionId: string;
  plan?: boolean;
  onAnnotate?: (range: PlanLineRange, quote: string) => void;
};

type SelectionInfo = { quote: string; range?: PlanLineRange; rect: DOMRect };

function readingRoot(node: Node) {
  const el = node instanceof Element ? node : node.parentElement;
  if (
    !el ||
    el.closest(
      "input,textarea,button,[contenteditable=true],[data-plan-inline-slot],.moc-plan-gutter,[data-md-actions],[data-md-hidden]",
    )
  )
    return null;
  return el.closest(".moc-prose")?.closest<HTMLElement>("[data-md-reader]");
}

function readSelection(area: ReadingArea, plan: boolean): SelectionInfo | null {
  const selection = window.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return null;
  const range = selection.getRangeAt(0);
  const root = readingRoot(range.startContainer);
  if (!root || !area.documents.has(root) || root !== readingRoot(range.endContainer)) return null;
  const annotation = plan && selectionDetails(selection, root, area.scrollRef.current);
  const quote = annotation ? annotation.quote : selectionQuote(selection);
  if (!quote) return null;
  return {
    quote,
    range: annotation ? annotation.range : undefined,
    rect: range.getBoundingClientRect(),
  };
}

export function ReadingSelection({ area, sessionId, plan = false, onAnnotate }: Props) {
  const [selection, setSelection] = useState<SelectionInfo | null>(null);
  useEffect(() => {
    const host = area.scrollRef.current;
    let dragging = false;
    const dismiss = () => setSelection(null);
    const sync = () => setSelection(readSelection(area, plan));
    const down = (event: Event) => {
      if (event.target instanceof Element && event.target.closest("[data-md-selection]")) return;
      dragging = true;
      dismiss();
    };
    const up = () => {
      dragging = false;
      sync();
    };
    const change = () => {
      if (!dragging) sync();
    };
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") dismiss();
      else if (event.shiftKey || event.key === "Shift") sync();
    };
    document.addEventListener("pointerdown", down);
    document.addEventListener("selectionchange", change);
    window.addEventListener("mouseup", up);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
    document.addEventListener("keyup", key);
    host?.addEventListener("scroll", dismiss, true);
    window.addEventListener("resize", dismiss);
    return () => {
      document.removeEventListener("pointerdown", down);
      document.removeEventListener("selectionchange", change);
      window.removeEventListener("mouseup", up);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      document.removeEventListener("keyup", key);
      host?.removeEventListener("scroll", dismiss, true);
      window.removeEventListener("resize", dismiss);
    };
  }, [area, plan]);

  return (
    selection &&
    createPortal(
      <SelectionBar
        selection={selection}
        sessionId={sessionId}
        onAnnotate={onAnnotate}
        dismiss={() => setSelection(null)}
      />,
      document.body,
    )
  );
}

function appendQuote(previous: string, quote: string) {
  return `${previous ? `${previous}\n\n` : ""}${quote.replace(/^/gm, "> ")}\n\n`;
}

function SelectionBar({
  selection,
  sessionId,
  onAnnotate,
  dismiss,
}: Pick<Props, "sessionId" | "onAnnotate"> & {
  selection: SelectionInfo;
  dismiss: () => void;
}) {
  const t = useT();
  const ref = useRef<HTMLDivElement>(null);
  const { quote, range, rect } = selection;
  const session = useTabs((state) => state.active);
  const writable = useTranscript((state) => {
    const view = state.bySession[sessionId];
    return !!view && !view.readOnly && !view.info.parent_session_id;
  });
  const ask = useTranscript((state) => state.asks[sessionId]?.[0]?.request_id);
  const askExpanded = useAsk((state) => !!ask && !state.byRequest[ask]?.parked);
  const agentFocused = useUi((state) => !!state.focusedAgents[sessionId]?.length);
  const canWrite = writable && session === sessionId;
  const canQuote = canWrite && !agentFocused && !askExpanded;
  const canAsk = canWrite && sessionId !== "draft-session";

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const above = rect.top - el.offsetHeight - 8;
    const top =
      above >= 4 ? above : Math.min(rect.bottom + 8, window.innerHeight - el.offsetHeight - 4);
    const left = Math.min(
      rect.left + (rect.width - el.offsetWidth) / 2,
      window.innerWidth - el.offsetWidth - 8,
    );
    el.style.top = `${Math.max(4, top)}px`;
    el.style.left = `${Math.max(8, left)}px`;
  }, [rect]);

  const act = (action: () => void) => () => {
    dismiss();
    window.getSelection()?.removeAllRanges();
    action();
  };
  const quoteDraft = () => {
    const composer = useComposer.getState();
    composer.setText(sessionId, appendQuote(composer.drafts[sessionId]?.text ?? "", quote));
    requestComposerFocus();
  };
  const askBtw = () => {
    const btw = useBtw.getState();
    btw.setDraft(sessionId, appendQuote(btw.drafts[sessionId] ?? "", quote));
    useUi.getState().set({ focusBtw: sessionId });
    usePanel.getState().openTab(sessionId, { kind: "btw" });
  };
  return (
    <div
      ref={ref}
      data-md-selection=""
      role="toolbar"
      aria-label={t("md.selection")}
      onMouseDown={(event) => event.preventDefault()}
      className="moc-fade-in fixed z-50 flex max-w-[calc(100vw-1rem)] flex-wrap items-center gap-1 rounded-[10px] bg-popover/95 p-1 whitespace-nowrap shadow-[var(--elevation-popover)] backdrop-blur-md"
    >
      {range && (
        <span className="px-1.5 font-mono text-2xs tabular-nums text-text-tertiary">
          {formatLineRange(range.startLine, range.endLine)}
        </span>
      )}
      {range && onAnnotate && (
        <Button size="xs" variant="ghost" onClick={act(() => onAnnotate(range, quote))}>
          <MessageSquarePlusIcon />
          {t("pr.annotate")}
        </Button>
      )}
      <Button size="xs" variant="ghost" onClick={act(() => void copyReadingText(quote))}>
        {t("common.copy")}
      </Button>
      {canQuote && (
        <Button size="xs" variant="ghost" onClick={act(quoteDraft)}>
          {t("md.quote")}
        </Button>
      )}
      {canAsk && (
        <Button size="xs" variant="ghost" onClick={act(askBtw)}>
          {t("md.ask_btw")}
        </Button>
      )}
    </div>
  );
}
