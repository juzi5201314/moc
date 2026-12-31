import { type RefObject, useCallback, useLayoutEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { currentLocale, type MsgKey, t } from "@/lib/i18n";
import type { ComposerEditorHandle } from "./composer-editor";

// DOM 类型库包含识别事件，但未声明各浏览器的识别器构造函数。
type Recognition = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: (event: SpeechRecognitionEvent) => void;
  onerror: (event: SpeechRecognitionErrorEvent) => void;
  onend: () => void;
  start(): void;
  stop(): void;
  abort(): void;
};

function speechRecognition() {
  if (typeof window === "undefined" || !window.isSecureContext) return;
  const browser = window as Window & {
    SpeechRecognition?: new () => Recognition;
    webkitSpeechRecognition?: new () => Recognition;
  };
  return browser.SpeechRecognition ?? browser.webkitSpeechRecognition;
}

function errorMessage(error: string): MsgKey {
  switch (error) {
    case "not-allowed":
    case "service-not-allowed":
      return "cb.dictation_denied";
    case "network":
      return "cb.dictation_network";
    case "no-speech":
      return "cb.dictation_silent";
    default:
      return "cb.dictation_failed";
  }
}

export function useDictation(
  draftKey: string | null,
  editor: RefObject<ComposerEditorHandle | null>,
) {
  const Recognizer = speechRecognition();
  const current = useRef<Recognition | null>(null);
  const [phase, setPhase] = useState<"idle" | "listening" | "stopping">("idle");

  const finish = useCallback(() => {
    const mic = current.current;
    if (!mic) return;
    current.current = null;
    editor.current?.dictate("", "");
    setPhase("idle");
    return mic;
  }, [editor]);

  // 主动停止要等最后一句定稿；离开草稿或发送时则先让回调失效，再关闭麦克风。
  const cancel = useCallback(() => finish()?.abort(), [finish]);
  const active = phase !== "idle";
  useLayoutEffect(() => {
    if (!active || draftKey === null) return;
    const onVisibility = () => {
      if (document.hidden) cancel();
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("pagehide", cancel);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("pagehide", cancel);
      cancel();
    };
  }, [active, draftKey, cancel]);

  const toggle = () => {
    if (!Recognizer || draftKey === null) return;
    try {
      if (current.current) {
        setPhase("stopping");
        current.current.stop();
        return;
      }
      const mic = new Recognizer();
      mic.lang = currentLocale() === "zh" ? "zh-CN" : "en-US";
      mic.continuous = true;
      mic.interimResults = true;
      // results 含此前所有定稿；临时部分可被整段改写，不能只取最后一项。
      let committed = 0;
      mic.onresult = ({ results }) => {
        if (current.current !== mic) return;
        let text = "";
        let interim = "";
        for (let i = committed; i < results.length; i++) {
          const result = results[i];
          if (result.isFinal) {
            text += result[0].transcript;
            committed = i + 1;
          } else {
            interim += result[0].transcript;
          }
        }
        editor.current?.dictate(text, interim);
      };
      mic.onerror = ({ error }) => {
        if (current.current !== mic) return;
        finish();
        if (error !== "aborted") toast.error(t(errorMessage(error)));
      };
      mic.onend = () => {
        if (current.current === mic) finish();
      };
      current.current = mic;
      setPhase("listening");
      mic.start();
    } catch (error) {
      cancel();
      const denied = error instanceof DOMException && error.name === "NotAllowedError";
      toast.error(t(denied ? "cb.dictation_denied" : "cb.dictation_failed"));
    }
  };

  return {
    supported: typeof Recognizer === "function",
    active,
    stopping: phase === "stopping",
    toggle,
    cancel,
  };
}
