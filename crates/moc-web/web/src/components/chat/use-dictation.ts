import { type RefObject, useCallback, useLayoutEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { currentLocale, type MsgKey, t } from "@/lib/i18n";
import type { ComposerEditorHandle } from "./composer-editor";

// DOM 类型库包含识别事件，但未声明各浏览器的识别器构造函数。
type Recognition = {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onstart: () => void;
  onspeechstart: () => void;
  onspeechend: () => void;
  onresult: (event: SpeechRecognitionEvent) => void;
  onerror: (event: SpeechRecognitionErrorEvent) => void;
  onend: () => void;
  start(): void;
  stop(): void;
  abort(): void;
};

const PAUSE_MS = 2_000;
const INITIAL_WAIT_MS = 10_000;

type Session = {
  mic: Recognition;
  timer?: number;
  stopping: boolean;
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
  const current = useRef<Session | null>(null);
  const [phase, setPhase] = useState<"idle" | "starting" | "listening" | "stopping">("idle");

  const finish = useCallback(() => {
    const session = current.current;
    if (!session) return;
    window.clearTimeout(session.timer);
    current.current = null;
    editor.current?.dictate("", "");
    setPhase("idle");
    return session.mic;
  }, [editor]);

  // 主动停止要等最后一句定稿；离开草稿或发送时则先让回调失效，再关闭麦克风。
  const cancel = useCallback(() => finish()?.abort(), [finish]);
  const stop = (session: Session) => {
    if (current.current !== session || session.stopping) return;
    session.stopping = true;
    window.clearTimeout(session.timer);
    setPhase("stopping");
    try {
      session.mic.stop();
    } catch {
      cancel();
      toast.error(t("cb.dictation_failed"));
    }
  };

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
    if (current.current) return stop(current.current);
    try {
      const mic = new Recognizer();
      mic.lang = currentLocale() === "zh" ? "zh-CN" : "en-US";
      mic.continuous = true;
      mic.interimResults = true;
      const session: Session = { mic, stopping: false };
      const listening = () => current.current === session && !session.stopping;
      const stopAfter = (delay: number) => {
        if (!listening()) return;
        window.clearTimeout(session.timer);
        session.timer = window.setTimeout(() => stop(session), delay);
      };
      // 等浏览器拿到麦克风再计时，授权弹窗里的等待不算静音。
      mic.onstart = () => {
        if (!listening()) return;
        setPhase("listening");
        stopAfter(INITIAL_WAIT_MS);
      };
      mic.onspeechstart = () => {
        if (listening()) window.clearTimeout(session.timer);
      };
      mic.onspeechend = () => stopAfter(PAUSE_MS);
      // results 含此前所有定稿；临时部分可被整段改写，不能只取最后一项。
      let committed = 0;
      mic.onresult = ({ results }) => {
        if (current.current !== session) return;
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
        // 连续模式下有些浏览器只在整个会话结束时发 speechend。
        if (text || interim) stopAfter(PAUSE_MS);
      };
      mic.onerror = ({ error }) => {
        if (current.current !== session) return;
        finish();
        if (error === "aborted" || (error === "no-speech" && committed > 0)) return;
        toast.error(t(errorMessage(error)));
      };
      mic.onend = () => {
        if (current.current === session) finish();
      };
      current.current = session;
      setPhase("starting");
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
    phase,
    toggle,
    cancel,
  };
}
