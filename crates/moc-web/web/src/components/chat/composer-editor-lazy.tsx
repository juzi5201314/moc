// 输入框编辑器懒加载宿主：与 editor-area.tsx 保持一致，将 CodeMirror 6 运行时隔离出首屏主包。
// 异步加载期间渲染等高、样式与无障碍属性一致的轻量 <textarea>，承接输入、IME 组字、焦点、
// 光标位置与快捷键；chunk 就绪后无损交接给 ComposerEditorHandle，且后续草稿切换不再闪回回退态。

import type { EditorView } from "@codemirror/view";
import {
  type ComponentType,
  type MutableRefObject,
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { cn } from "@/lib/utils";
import type {
  ComposerEditorHandle,
  ComposerEditorProps,
  handleInputHistory as ComposerHandleInputHistory,
} from "./composer-editor";
import { editorMaxHeight } from "./composer-layout";

type EditorComponent = ComponentType<ComposerEditorProps>;
type EditorLoader = () => Promise<{ default: EditorComponent }>;

let cachedEditor: EditorComponent | null = null;
let cachedHandleInputHistory: typeof ComposerHandleInputHistory | null = null;
let defaultLoaderPromise: Promise<{ default: EditorComponent }> | null = null;

function defaultLoadComposerEditor(): Promise<{ default: EditorComponent }> {
  if (!defaultLoaderPromise) {
    defaultLoaderPromise = import("./composer-editor").then((module) => {
      cachedEditor = module.ComposerEditor;
      cachedHandleInputHistory = module.handleInputHistory;
      return { default: module.ComposerEditor };
    });
  }
  return defaultLoaderPromise;
}

/** 代理到已按需加载的 CodeMirror 历史翻阅逻辑，避免主包静态引入 composer-editor。 */
export function handleInputHistory(
  event: KeyboardEvent,
  view: EditorView | null,
  browse: (direction: "up" | "down", caret: number) => { text: string; caret: number } | undefined,
): boolean {
  if (!view || !cachedHandleInputHistory) return false;
  return cachedHandleInputHistory(event, view, browse);
}

type HandoffState = {
  focused: boolean;
  caret: number | null;
  pendingFocus: boolean;
  pendingCaret: number | null;
  pendingInterim: string;
};

type FallbackProps = {
  value: string;
  placeholder: string;
  className?: string;
  minHeight: number;
  maxHeight: number;
  attributes: Record<string, string>;
  onChange: ComposerEditorProps["onChange"];
  onCursor: ComposerEditorProps["onCursor"];
  onBlur?: ComposerEditorProps["onBlur"];
  onKeyDown: ComposerEditorProps["onKeyDown"];
  textareaRef: MutableRefObject<HTMLTextAreaElement | null>;
  handoffRef: MutableRefObject<HandoffState>;
  onComposingChange: (composing: boolean) => void;
};

function ComposerEditorFallback({
  value,
  placeholder,
  className,
  minHeight,
  maxHeight,
  attributes,
  onChange,
  onCursor,
  onBlur,
  onKeyDown,
  textareaRef,
  handoffRef,
  onComposingChange,
}: FallbackProps) {
  const composingRef = useRef(false);

  // 同步外部 pendingFocus / pendingCaret（如加载期间外部调用 ref.focus()）。
  useLayoutEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    const handoff = handoffRef.current;
    if (handoff.pendingCaret !== null) {
      const pos = Math.min(handoff.pendingCaret, el.value.length);
      el.focus();
      el.setSelectionRange(pos, pos);
      handoff.focused = true;
      handoff.caret = pos;
      handoff.pendingFocus = false;
      handoff.pendingCaret = null;
    } else if (handoff.pendingFocus) {
      el.focus();
      handoff.focused = true;
      handoff.caret = el.selectionStart ?? el.value.length;
      handoff.pendingFocus = false;
    }
  }, [handoffRef, textareaRef]);

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing || composingRef.current) return;
    // Shift+Enter / Alt+Enter 在回退输入框里同样插入换行。
    if (event.key === "Enter" && (event.shiftKey || event.altKey)) {
      const el = event.currentTarget;
      const start = el.selectionStart ?? el.value.length;
      const end = el.selectionEnd ?? start;
      const next = `${el.value.slice(0, start)}\n${el.value.slice(end)}`;
      const caret = start + 1;
      event.preventDefault();
      handoffRef.current.caret = caret;
      onChange(next, caret, true, false);
      requestAnimationFrame(() => {
        if (textareaRef.current === el) {
          el.setSelectionRange(caret, caret);
        }
      });
      return;
    }
    onKeyDown(event.nativeEvent, null);
  };

  const { enterkeyhint, ...textareaAttributes } = attributes;

  return (
    <textarea
      ref={textareaRef}
      value={value}
      placeholder={placeholder.replaceAll("`", "")}
      rows={1}
      style={{ minHeight: `${minHeight}px`, maxHeight: editorMaxHeight(maxHeight) }}
      className={cn(
        "moc-composer-input block w-full resize-none overflow-y-auto bg-transparent px-4 pt-4 pb-1.5 text-foreground caret-foreground outline-none placeholder:text-text-tertiary",
        className,
      )}
      {...textareaAttributes}
      enterKeyHint={
        enterkeyhint as
          | "enter"
          | "done"
          | "go"
          | "next"
          | "previous"
          | "search"
          | "send"
          | undefined
      }
      onFocus={(event) => {
        handoffRef.current.focused = true;
        handoffRef.current.caret =
          event.currentTarget.selectionStart ?? event.currentTarget.value.length;
      }}
      onBlur={() => {
        handoffRef.current.focused = false;
        onBlur?.();
      }}
      onCompositionStart={() => {
        composingRef.current = true;
        onComposingChange(true);
      }}
      onCompositionEnd={(event) => {
        composingRef.current = false;
        onComposingChange(false);
        const caret = event.currentTarget.selectionStart ?? event.currentTarget.value.length;
        handoffRef.current.caret = caret;
        onChange(event.currentTarget.value, caret, true, false);
      }}
      onChange={(event) => {
        const el = event.currentTarget;
        const caret = el.selectionStart ?? el.value.length;
        handoffRef.current.caret = caret;
        const inputType = (event.nativeEvent as InputEvent).inputType ?? "";
        const deleted = inputType.startsWith("delete");
        const typed = !deleted;
        onChange(el.value, caret, typed, deleted);
      }}
      onSelect={(event) => {
        const caret = event.currentTarget.selectionStart ?? event.currentTarget.value.length;
        handoffRef.current.caret = caret;
        onCursor(caret);
      }}
      onKeyDown={handleKeyDown}
    />
  );
}

export type LazyComposerEditorProps = ComposerEditorProps & {
  /** 仅用于测试注入可控的异步加载器。 */
  editorLoader?: EditorLoader;
};

export function LazyComposerEditor({ ref, editorLoader, ...props }: LazyComposerEditorProps) {
  const realRef = useRef<ComposerEditorHandle | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const handoffRef = useRef<HandoffState>({
    focused: false,
    caret: null,
    pendingFocus: false,
    pendingCaret: null,
    pendingInterim: "",
  });
  const onChangeRef = useRef(props.onChange);
  onChangeRef.current = props.onChange;
  const [composing, setComposing] = useState(false);

  // 模块已缓存时（如切换草稿 key 重建实例）首帧直接同步命中，杜绝回退闪烁；
  // 未就绪时通过异步动态导入加载，并保持 fallback <textarea> 节点在加载与 IME 组字期间稳定不重建。
  const [resolvedEditor, setResolvedEditor] = useState<EditorComponent | null>(() =>
    editorLoader ? null : cachedEditor,
  );
  const loaderRef = useRef(editorLoader);
  loaderRef.current = editorLoader;

  useEffect(() => {
    if (resolvedEditor) return;
    let active = true;
    const load = loaderRef.current ?? defaultLoadComposerEditor;
    void load().then((module) => {
      if (active) {
        setResolvedEditor(() => module.default);
      }
    });
    return () => {
      active = false;
    };
  }, [resolvedEditor]);

  const attachRealEditor = useCallback((handle: ComposerEditorHandle | null) => {
    realRef.current = handle;
    if (!handle) return;
    const handoff = handoffRef.current;
    if (handoff.pendingInterim) {
      const preview = handoff.pendingInterim;
      handoff.pendingInterim = "";
      handle.dictate("", preview);
    }
    if (handoff.pendingCaret !== null) {
      const target = handoff.pendingCaret;
      handoff.pendingCaret = null;
      handoff.pendingFocus = false;
      handoff.focused = false;
      handle.setCaret(target);
      return;
    }
    if (handoff.focused || handoff.pendingFocus) {
      const target = handoff.caret;
      handoff.pendingFocus = false;
      handoff.focused = false;
      if (target !== null) {
        handle.setCaret(target);
      } else {
        handle.focus();
      }
    }
  }, []);

  useImperativeHandle(
    ref,
    () => ({
      focus: () => {
        if (realRef.current) {
          realRef.current.focus();
          return;
        }
        if (textareaRef.current) {
          textareaRef.current.focus();
          handoffRef.current.focused = true;
          handoffRef.current.caret =
            textareaRef.current.selectionStart ?? textareaRef.current.value.length;
        } else {
          handoffRef.current.pendingFocus = true;
        }
      },
      dictate: (text, interim) => {
        if (realRef.current) {
          realRef.current.dictate(text, interim);
          return;
        }
        handoffRef.current.pendingInterim = interim;
        if (text && textareaRef.current) {
          const el = textareaRef.current;
          const start = el.selectionStart ?? el.value.length;
          const end = el.selectionEnd ?? start;
          const next = `${el.value.slice(0, start)}${text}${el.value.slice(end)}`;
          const caret = start + text.length;
          handoffRef.current.caret = caret;
          onChangeRef.current(next, caret, true, false);
          requestAnimationFrame(() => {
            if (textareaRef.current === el) {
              el.setSelectionRange(caret, caret);
            }
          });
        }
      },
      setCaret: (position) => {
        if (realRef.current) {
          realRef.current.setCaret(position);
          return;
        }
        if (textareaRef.current) {
          const pos = Math.min(position, textareaRef.current.value.length);
          textareaRef.current.focus();
          textareaRef.current.setSelectionRange(pos, pos);
          handoffRef.current.focused = true;
          handoffRef.current.caret = pos;
        } else {
          handoffRef.current.pendingCaret = position;
          handoffRef.current.pendingFocus = true;
        }
      },
      element: () => realRef.current?.element() ?? textareaRef.current,
      commandChipElement: () => realRef.current?.commandChipElement() ?? null,
    }),
    [],
  );

  // IME 组字期间暂缓切换到 CodeMirror，避免中断输入法组合态。
  if (resolvedEditor && !composing) {
    const Resolved = resolvedEditor;
    return <Resolved {...props} ref={attachRealEditor} />;
  }

  return (
    <ComposerEditorFallback
      value={props.value}
      placeholder={props.placeholder}
      className={props.className}
      minHeight={props.minHeight}
      maxHeight={props.maxHeight}
      attributes={props.attributes}
      onChange={props.onChange}
      onCursor={props.onCursor}
      onBlur={props.onBlur}
      onKeyDown={props.onKeyDown}
      textareaRef={textareaRef}
      handoffRef={handoffRef}
      onComposingChange={setComposing}
    />
  );
}
