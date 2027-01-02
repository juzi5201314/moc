// 输入框编辑器：CodeMirror 6 承载纯文本，有效引用渲染成整体控件。
//
// 文本模型仍是纯字符串——补全、斜杠命令与发送都按字符串运算；控件只是替换装饰，
// 并登记为原子范围：光标跨过、退格删除都按整体处理。控件的 DOM 槽位由 CodeMirror
// 创建，内容经 React portal 渲染（与对话区共用同一个 RefChip，也能拿到 Tooltip 上下文）。

import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import {
  Annotation,
  Compartment,
  EditorState,
  type Extension,
  Prec,
  StateEffect,
  StateField,
  Transaction,
} from "@codemirror/state";
import {
  Decoration,
  type DecorationSet,
  EditorView,
  keymap,
  placeholder as placeholderText,
  WidgetType,
} from "@codemirror/view";
import { Maximize2Icon, Minimize2Icon } from "lucide-react";
import {
  type CSSProperties,
  type Ref,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { KBD } from "@/components/common/icon-button";
import { RefChip, type RefChipData } from "@/components/common/ref-chip";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { useMobile } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { editorMaxHeight, observeEditorShrink } from "./composer-layout";

export type EditorChip = { from: number; to: number; chip: RefChipData };

export type ComposerEditorHandle = {
  focus: () => void;
  setCaret: (position: number) => void;
  dictate: (text: string, interim: string) => void;
  element: () => HTMLElement | null;
  /** 当前编辑器里命令胶囊的真实 DOM 节点（供参数编辑浮层锚定）。 */
  commandChipElement: () => HTMLElement | null;
};

export type ComposerEditorProps = {
  /** 切换会话或提问草稿时重建 EditorState 以隔离撤销栈，同时复用底层 EditorView DOM 实例。 */
  draftKey?: string;
  value: string;
  dictating?: boolean;
  /** 正在翻阅的历史是临时预览，清空或切换范围时不能将其存进撤销栈。 */
  historyPreview?: boolean;
  /** 升序、互不重叠，坐标对应 `value`。 */
  chips: EditorChip[];
  placeholder: string;
  /** 紧跟在当前文本末尾的轻量行内参数占位提示（如 `/ask ` 后的引导文案），不参与文本内容。 */
  ghostHint?: string;
  className?: string;
  minHeight: number;
  maxHeight: number;
  attributes: Record<string, string>;
  /** `typed`：逐字键入；`deleted`：退格/前向删除（用于保持未成形 token 的键入保护）。 */
  onChange: (value: string, cursor: number, typed: boolean, deleted?: boolean) => void;
  onCursor: (cursor: number) => void;
  onBlur?: () => void;
  /** 点击可交互胶囊（如带非自然语言参数的命令胶囊）时触发。 */
  onChipClick?: (chip: EditorChip, element: HTMLElement) => void;
  /** 返回 true 表示已处理，编辑器不再按默认键位响应。回退 textarea 阶段 view 为 null。 */
  onKeyDown: (event: KeyboardEvent, view: EditorView | null) => boolean;
  onPaste: (event: ClipboardEvent, view: EditorView) => boolean;
  onCopy: (event: ClipboardEvent, view: EditorView, cut: boolean) => boolean;
  ref?: Ref<ComposerEditorHandle>;
};

/** 控件槽位登记：CodeMirror 建/改/毁 DOM 时通知 React 同步 portal。 */
type SlotHost = {
  mount: (element: HTMLElement, entry: EditorChip) => void;
  update: (element: HTMLElement, entry: EditorChip) => void;
  unmount: (element: HTMLElement) => void;
};

function sameArgs(left?: string[], right?: string[]): boolean {
  if (left === right) return true;
  if (!left || !right || left.length !== right.length) return false;
  return left.every((item, index) => item === right[index]);
}

class ChipWidget extends WidgetType {
  readonly entry: EditorChip;
  readonly host: SlotHost;
  constructor(entry: EditorChip, host: SlotHost) {
    super();
    this.entry = entry;
    this.host = host;
  }
  eq(other: ChipWidget) {
    return (
      other.entry.from === this.entry.from &&
      other.entry.to === this.entry.to &&
      other.entry.chip.kind === this.entry.chip.kind &&
      other.entry.chip.label === this.entry.chip.label &&
      other.entry.chip.iconPath === this.entry.chip.iconPath &&
      other.entry.chip.detail === this.entry.chip.detail &&
      other.entry.chip.thumb === this.entry.chip.thumb &&
      other.entry.chip.interactive === this.entry.chip.interactive &&
      other.entry.chip.active === this.entry.chip.active &&
      other.entry.chip.tone === this.entry.chip.tone &&
      sameArgs(other.entry.chip.args, this.entry.chip.args)
    );
  }
  toDOM() {
    const element = document.createElement("span");
    element.className = "cm-ref-chip";
    element.dataset.chipKind = this.entry.chip.kind;
    this.host.mount(element, this.entry);
    return element;
  }
  /** 同类胶囊原地复用 DOM 节点，避免参数变化时锚定其上的编辑浮层跳动或重建。 */
  updateDOM(element: HTMLElement) {
    if (element.dataset.chipKind !== this.entry.chip.kind) return false;
    this.host.update(element, this.entry);
    return true;
  }
  ignoreEvent(event: Event) {
    if (!this.entry.chip.interactive) return false;
    return (
      event.type === "mousedown" ||
      event.type === "pointerdown" ||
      event.type === "mouseup" ||
      event.type === "pointerup" ||
      event.type === "click"
    );
  }
  destroy(element: HTMLElement) {
    this.host.unmount(element);
  }
}

class GhostHintWidget extends WidgetType {
  readonly text: string;
  readonly interim: boolean;
  constructor(text: string, interim: boolean) {
    super();
    this.text = text;
    this.interim = interim;
  }
  eq(other: GhostHintWidget) {
    return other.text === this.text && other.interim === this.interim;
  }
  toDOM() {
    const span = document.createElement("span");
    span.className = cn(
      "pointer-events-none select-none",
      this.interim
        ? "text-muted-foreground underline decoration-brand/60 decoration-dotted underline-offset-4"
        : "text-text-tertiary",
    );
    span.setAttribute("aria-hidden", "true");
    span.dataset.slot = this.interim ? "dictation-preview" : "composer-ghost-hint";
    span.textContent = this.text;
    return span;
  }
  ignoreEvent() {
    return true;
  }
}

const setChips = StateEffect.define<DecorationSet>();
const chipField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, transaction) {
    let next = value.map(transaction.changes);
    for (const effect of transaction.effects) if (effect.is(setChips)) next = effect.value;
    return next;
  },
  provide: (field) => [
    EditorView.decorations.from(field),
    EditorView.atomicRanges.of((view) => view.state.field(field)),
  ],
});

const setGhostHint = StateEffect.define<DecorationSet>();
const ghostHintField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, transaction) {
    let next = value.map(transaction.changes);
    for (const effect of transaction.effects) if (effect.is(setGhostHint)) next = effect.value;
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});

// 临时转写随选区移动，不写进文档，也不必每次刷新都重建引用装饰。
const setInterim = StateEffect.define<string>();
const interimField = StateField.define<string>({
  create: () => "",
  update(value, transaction) {
    for (const effect of transaction.effects) if (effect.is(setInterim)) return effect.value;
    return value;
  },
  provide: (field) =>
    EditorView.decorations.compute([field, "selection"], (state) =>
      buildGhostDecorations(state.selection.main.head, state.field(field), true),
    ),
});

// 预览不移动光标，长句折行时需要单独让末尾留在输入框内。
const revealPreview = {
  read(view: EditorView) {
    const preview = view.contentDOM.querySelector('[data-slot="dictation-preview"]');
    if (!preview) return 0;
    return preview.getBoundingClientRect().bottom - view.scrollDOM.getBoundingClientRect().bottom;
  },
  write(overflow: number, view: EditorView) {
    if (overflow > 0) view.scrollDOM.scrollTop += overflow;
  },
};

/** 外部同步写入的标记：不回调 onChange，避免与受控 value 互相触发。 */
const external = Annotation.define<boolean>();

/** 单行直接翻阅；多行须到文首/文末，软换行也要先让编辑器在行间移动。 */
export function handleInputHistory(
  event: KeyboardEvent,
  view: EditorView,
  browse: (direction: "up" | "down", caret: number) => { text: string; caret: number } | undefined,
): boolean {
  if (event.shiftKey || event.ctrlKey || event.altKey || event.metaKey) return false;
  const { doc, selection } = view.state;
  if (selection.ranges.length !== 1 || !selection.main.empty) return false;
  const down = event.key === "ArrowDown";
  const boundary = down ? doc.length : 0;
  const { head } = selection.main;
  if (head !== boundary) {
    if (doc.lines > 1 || view.moveToLineBoundary(selection.main, down, true).head !== boundary) {
      return false;
    }
  }
  const next = browse(down ? "down" : "up", head);
  if (!next) return false;
  // 文本与选区同一事务落定，连续按键不依赖下一帧；翻阅本身不进撤销栈。
  view.dispatch({
    changes: { from: 0, to: doc.length, insert: next.text },
    selection: { anchor: next.caret },
    scrollIntoView: true,
    annotations: [external.of(true), Transaction.addToHistory.of(false)],
  });
  return true;
}

const placeholderConf = new Compartment();
const attributesConf = new Compartment();

const MOBILE_LINES = 3;

// CodeMirror 每次创建主题都会注册新样式。高度由外层变量传入，所有草稿共用同一主题。
const baseTheme = EditorView.theme({
  "&": {
    color: "inherit",
    backgroundColor: "transparent",
    fontSize: "inherit",
    minHeight: "var(--composer-min-height)",
  },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": {
    fontFamily: "inherit",
    lineHeight: "inherit",
    overflowX: "hidden",
    overflowY: "auto",
    maxHeight: "var(--composer-max-height)",
  },
  ".cm-content": {
    padding: "var(--composer-content-padding, 16px 16px 6px)",
    caretColor: "var(--foreground)",
  },
  ".cm-line": { padding: "0" },
  "&.cm-focused .cm-cursor": { borderLeftColor: "var(--foreground)" },
  ".cm-placeholder": { color: "var(--text-tertiary)" },
});

/** 占位文案：反引号包住的按键组合渲染成键帽（`Ctrl+Enter` → Ctrl ↵）。 */
function placeholderContent(text: string): Extension {
  if (!text.includes("`")) return placeholderText(text);
  const render = () => {
    const root = document.createElement("span");
    text.split("`").forEach((part, index) => {
      if (index % 2 === 0) {
        if (part) root.append(part);
        return;
      }
      // 按键组合整体不折行，避免窄宽度下把 Ctrl 和 ↵ 拆到两行。
      const group = document.createElement("span");
      group.className = "inline-flex items-center gap-1 whitespace-nowrap";
      for (const key of part.split("+")) {
        const kbd = document.createElement("kbd");
        kbd.className = KBD;
        kbd.textContent = key === "Enter" ? "↵" : key;
        group.append(kbd);
      }
      root.append(group);
    });
    return root;
  };
  return [
    placeholderText(render),
    EditorView.contentAttributes.of({ "aria-placeholder": text.replaceAll("`", "") }),
  ];
}

function buildChipDecorations(value: string, chips: EditorChip[], host: SlotHost): DecorationSet {
  if (!chips.length) return Decoration.none;
  return Decoration.set(
    chips
      .filter((entry) => entry.to <= value.length && entry.from < entry.to)
      .map((entry) =>
        Decoration.replace({ widget: new ChipWidget(entry, host) }).range(entry.from, entry.to),
      ),
    true,
  );
}

function buildGhostDecorations(position: number, text?: string, interim = false): DecorationSet {
  if (!text) return Decoration.none;
  const widget = new GhostHintWidget(text, interim);
  return Decoration.set([Decoration.widget({ widget, side: 1 }).range(position)]);
}

export function ComposerEditor({
  draftKey,
  value,
  dictating = false,
  historyPreview = false,
  chips,
  placeholder,
  ghostHint,
  className,
  minHeight,
  maxHeight,
  attributes,
  onChange,
  onCursor,
  onBlur,
  onChipClick,
  onKeyDown,
  onPaste,
  onCopy,
  ref,
}: ComposerEditorProps) {
  const t = useT();
  const mobile = useMobile();
  const [overflowing, setOverflowing] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const hostRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const lastDraftKeyRef = useRef(draftKey);
  const wasPreview = useRef(false);
  const configRef = useRef({ placeholder, attributes });
  configRef.current = { placeholder, attributes };
  const handlers = useRef({ onChange, onCursor, onBlur, onChipClick, onKeyDown, onPaste, onCopy });
  handlers.current = { onChange, onCursor, onBlur, onChipClick, onKeyDown, onPaste, onCopy };
  const [slots, setSlots] = useState<ReadonlyMap<HTMLElement, EditorChip>>(new Map());
  const slotIds = useRef(new WeakMap<HTMLElement, number>());
  const nextSlot = useRef(0);
  const slotHost = useRef<SlotHost>({
    mount: (element, entry) => {
      slotIds.current.set(element, nextSlot.current++);
      setSlots((current) => new Map(current).set(element, entry));
    },
    update: (element, entry) => {
      setSlots((current) => new Map(current).set(element, entry));
    },
    unmount: (element) =>
      setSlots((current) => {
        const next = new Map(current);
        next.delete(element);
        return next;
      }),
  });

  const createState = useRef((doc: string) => {
    const cfg = configRef.current;
    return EditorState.create({
      doc,
      extensions: [
        history(),
        EditorView.lineWrapping,
        baseTheme,
        chipField,
        ghostHintField,
        interimField,
        placeholderConf.of(placeholderContent(cfg.placeholder)),
        attributesConf.of(EditorView.contentAttributes.of(cfg.attributes)),
        Prec.highest(
          EditorView.domEventHandlers({
            keydown: (event, view) =>
              !event.isComposing && !view.composing && handlers.current.onKeyDown(event, view),
            paste: (event, view) => handlers.current.onPaste(event, view),
            copy: (event, view) => handlers.current.onCopy(event, view, false),
            cut: (event, view) => handlers.current.onCopy(event, view, true),
            blur: () => {
              handlers.current.onBlur?.();
              return false;
            },
            // 拖入的文件交给外层拖放区上传；CodeMirror 默认会把文件当文本读进来
            drop: (event) => Boolean(event.dataTransfer?.files.length),
          }),
        ),
        keymap.of([...defaultKeymap, ...historyKeymap]),
        EditorView.updateListener.of((update) => {
          const head = update.state.selection.main.head;
          if (
            update.docChanged &&
            !update.transactions.some((transaction) => transaction.annotation(external))
          ) {
            const typed = update.transactions.some((transaction) =>
              transaction.isUserEvent("input.type"),
            );
            const deleted = update.transactions.some((transaction) =>
              transaction.isUserEvent("delete"),
            );
            handlers.current.onChange(update.state.doc.toString(), head, typed, deleted);
          } else if (update.selectionSet) {
            handlers.current.onCursor(head);
          }
        }),
      ],
    });
  });

  // 在同步装饰前创建编辑器；切换草稿时复用同一个 EditorView，仅替换 EditorState。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 初始值只在创建时使用
  useLayoutEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const view = new EditorView({
      parent: host,
      state: createState.current(value),
    });
    viewRef.current = view;
    const disconnect = observeEditorShrink(view.scrollDOM, () => {
      if (view.hasFocus) {
        view.dispatch({ effects: EditorView.scrollIntoView(view.state.selection.main.head) });
      }
    });
    return () => {
      disconnect?.();
      view.destroy();
      viewRef.current = null;
    };
  }, []);

  // 观察内容而非限高后的滚动区，软换行、引用胶囊和旋转屏幕都会改变实际行数。
  const measureLines = mobile && (value.length > 0 || dictating);
  useLayoutEffect(() => {
    const content = viewRef.current?.contentDOM;
    if (!measureLines || !content || typeof ResizeObserver === "undefined") {
      setOverflowing(false);
      setExpanded(false);
      return;
    }
    const observer = new ResizeObserver(([entry]) => {
      const lineHeight = Number.parseFloat(getComputedStyle(content).lineHeight);
      const overflow = entry.contentRect.height > MOBILE_LINES * lineHeight;
      setOverflowing(overflow);
      if (!overflow) setExpanded(false);
    });
    observer.observe(content);
    return () => observer.disconnect();
  }, [measureLines]);

  // 受控内容与控件装饰：草稿切换时重置 EditorState 以隔离撤销栈；同草稿只替换差异段以保住光标与撤销栈。
  useLayoutEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    const decorations = buildChipDecorations(value, chips, slotHost.current);
    const changedDraft = lastDraftKeyRef.current !== draftKey;
    const ghostDecorations = buildGhostDecorations(
      value.length,
      value && !dictating ? ghostHint : undefined,
    );
    const addToHistory = !wasPreview.current && !historyPreview;
    wasPreview.current = historyPreview;
    const state = changedDraft ? createState.current(value) : view.state;
    // 普通键入已经写入 CodeMirror，回传的受控值没有改变装饰时不再派发空事务。
    const effects = [];
    if (decorations !== state.field(chipField)) effects.push(setChips.of(decorations));
    if (ghostDecorations !== state.field(ghostHintField)) {
      effects.push(setGhostHint.of(ghostDecorations));
    }
    if (changedDraft) {
      lastDraftKeyRef.current = draftKey;
      setExpanded(false);
      // 先装好装饰再替换视图，避免先挂载纯文本又同步读取选区。
      view.setState(effects.length ? state.update({ effects }).state : state);
      return;
    }
    const current = state.doc.toString();
    if (current === value) {
      if (effects.length) view.dispatch({ effects });
      return;
    }
    let start = 0;
    while (start < current.length && start < value.length && current[start] === value[start])
      start++;
    let end = 0;
    while (
      end < current.length - start &&
      end < value.length - start &&
      current[current.length - 1 - end] === value[value.length - 1 - end]
    )
      end++;
    view.dispatch({
      changes: {
        from: start,
        to: current.length - end,
        insert: value.slice(start, value.length - end),
      },
      annotations: [external.of(true), Transaction.addToHistory.of(addToHistory)],
      effects,
    });
  }, [draftKey, value, chips, ghostHint, historyPreview, dictating]);

  useLayoutEffect(() => {
    const content = dictating ? [] : placeholderContent(placeholder);
    viewRef.current?.dispatch({ effects: placeholderConf.reconfigure(content) });
  }, [placeholder, dictating]);

  const attributesKey = JSON.stringify(attributes);
  // biome-ignore lint/correctness/useExhaustiveDependencies: attributesKey 是 attributes 的内容指纹
  useEffect(() => {
    viewRef.current?.dispatch({
      effects: attributesConf.reconfigure(EditorView.contentAttributes.of(attributes)),
    });
  }, [attributesKey]);

  useImperativeHandle(
    ref,
    () => ({
      focus: () => viewRef.current?.focus(),
      dictate: (text, preview) => {
        const view = viewRef.current;
        if (!view) return;
        const effects = setInterim.of(preview);
        if (text) {
          view.dispatch({
            ...view.state.replaceSelection(text),
            userEvent: "input",
            scrollIntoView: true,
            effects,
          });
        } else if (preview !== view.state.field(interimField)) {
          view.dispatch({ effects });
        }
        if (preview) view.requestMeasure(revealPreview);
      },
      setCaret: (position) => {
        const view = viewRef.current;
        if (!view) return;
        const anchor = Math.min(position, view.state.doc.length);
        view.dispatch({ selection: { anchor }, scrollIntoView: true });
        view.focus();
      },
      element: () => viewRef.current?.dom ?? null,
      commandChipElement: () =>
        hostRef.current?.querySelector<HTMLElement>('.cm-ref-chip[data-chip-kind="command"]') ??
        null,
    }),
    [],
  );

  const limit = editorMaxHeight(maxHeight);
  // 手机端将上下留白移到滚动区外，右边固定留出图标位置，显隐时文字不重新折行。
  return (
    <div
      ref={hostRef}
      className={cn("moc-composer-input w-full", mobile && "relative pt-4 pb-1.5", className)}
      style={
        {
          "--composer-content-padding": mobile ? "0 44px 0 16px" : undefined,
          "--composer-min-height": mobile ? "0px" : `${minHeight}px`,
          "--composer-max-height": mobile && !expanded ? `min(${MOBILE_LINES}lh, ${limit})` : limit,
        } as CSSProperties
      }
    >
      {mobile && overflowing && (
        <Button
          type="button"
          variant="ghost"
          size="icon-lg"
          className="absolute top-1 right-1"
          aria-label={t(expanded ? "cb.collapse_input" : "cb.expand_input")}
          aria-expanded={expanded}
          onPointerDown={(event) => event.preventDefault()}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? <Minimize2Icon /> : <Maximize2Icon />}
        </Button>
      )}
      {[...slots].map(([element, entry]) =>
        createPortal(
          <RefChip
            chip={entry.chip}
            onClick={
              entry.chip.interactive
                ? () => handlers.current.onChipClick?.(entry, element)
                : undefined
            }
          />,
          element,
          String(slotIds.current.get(element)),
        ),
      )}
    </div>
  );
}
