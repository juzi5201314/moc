// 子代理消息输入框：侧面板与 Full View 共用，走 `agent/message`（`from_user: true`）
// 实现运行中注入收件箱、空闲态唤醒新一轮，同时自动遵守父只读与 sidekick 门控。

import { ArrowUpIcon, Loader2Icon, LockIcon, SquareIcon } from "lucide-react";
import { useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { AgentMessageResult } from "@/protocol/types";
import { useTranscript } from "@/store/transcript";

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function SubagentComposer({
  parentSessionId,
  agentId,
  variant = "panel",
  onEscapeEmpty,
}: {
  parentSessionId: string;
  agentId: string;
  /** `panel` 紧凑贴底；`full` 对齐主舞台对话列宽与托盘层次。 */
  variant?: "panel" | "full";
  /** Full View 下输入框为空时按 Esc 返回父会话。 */
  onEscapeEmpty?: () => void;
}) {
  const t = useT();
  const parentReadOnly = useTranscript((state) =>
    Boolean(state.bySession[parentSessionId]?.readOnly),
  );
  const agentInfo = useTranscript((state) => state.bySession[parentSessionId]?.agents[agentId]);
  const childRunning = useTranscript((state) => Boolean(state.bySession[agentId]?.running));
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  const active = childRunning || agentInfo?.status === "running" || agentInfo?.status === "queued";
  const isSidekick = agentInfo?.preset === "sidekick";
  const blockedReason = parentReadOnly
    ? t("ag.msg_readonly")
    : isSidekick
      ? t("ag.msg_sidekick")
      : null;

  const stop = async () => {
    if (stopping) return;
    setStopping(true);
    try {
      await rpc.call("agent/stop", { session_id: parentSessionId, agent_id: agentId });
    } catch (error) {
      toast.error(t("cb.stop_failed", { error: errorText(error) }));
    } finally {
      setStopping(false);
    }
  };

  const send = async () => {
    const trimmed = text.trim();
    if (!trimmed || sending || blockedReason) return;
    setSending(true);
    setText("");
    try {
      const result = await rpc.call<AgentMessageResult>("agent/message", {
        session_id: parentSessionId,
        target: agentId,
        message: trimmed,
        from_user: true,
      });
      const receipt = result.receipts[0];
      if (!receipt || receipt.outcome === "failed") {
        setText(trimmed);
        toast.error(t("ag.msg_failed", { error: receipt?.error ?? "failed" }));
        return;
      }
      if (receipt.outcome === "injected") {
        toast(t("ag.msg_injected"));
      }
    } catch (error) {
      setText(trimmed);
      toast.error(t("ag.msg_failed", { error: errorText(error) }));
    } finally {
      setSending(false);
      requestAnimationFrame(() => textareaRef.current?.focus());
    }
  };

  const canSend = text.trim().length > 0 && !sending && !blockedReason;

  if (blockedReason) {
    return (
      <div className={cn("shrink-0", variant === "full" ? "pb-4" : "p-2.5 pt-0")}>
        <div
          className={cn(
            "flex items-center gap-2 rounded-xl bg-muted px-3 py-2 text-xs text-muted-foreground",
            variant === "full" && "moc-chat-column min-h-11 rounded-2xl px-4 py-2.5 text-ui",
          )}
        >
          <LockIcon className="size-3.5 shrink-0" />
          <span className="min-w-0 flex-1 truncate">{blockedReason}</span>
        </div>
      </div>
    );
  }

  const card = (
    <div
      className={cn(
        "flex items-end gap-1.5 bg-card",
        variant === "full"
          ? "rounded-[16px] p-2 pl-3"
          : "rounded-xl p-1.5 pl-2.5 shadow-[var(--elevation-composer-inset)]",
      )}
    >
      <textarea
        ref={textareaRef}
        value={text}
        rows={1}
        disabled={sending}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Escape" && !text && onEscapeEmpty) {
            event.preventDefault();
            onEscapeEmpty();
            return;
          }
          if (event.key === "Enter" && !event.shiftKey && !event.altKey) {
            event.preventDefault();
            void send();
          }
        }}
        placeholder={t("ag.msg_ph")}
        aria-label={t("ag.msg_ph")}
        className={cn(
          "max-h-32 min-h-7 flex-1 resize-none bg-transparent py-1 leading-5 text-foreground outline-none placeholder:text-text-tertiary",
          variant === "full" ? "text-chat" : "text-ui",
        )}
      />
      <div className="flex shrink-0 items-center gap-1">
        {active && text.trim().length > 0 && (
          <IconButton
            label={t("keys.stop")}
            size="sm"
            disabled={stopping}
            onClick={() => void stop()}
          >
            {stopping ? (
              <Loader2Icon className="animate-spin" />
            ) : (
              <SquareIcon className="size-3 fill-current" />
            )}
          </IconButton>
        )}
        {active && !canSend && !sending ? (
          <button
            type="button"
            disabled={stopping}
            onClick={() => void stop()}
            aria-label={t("keys.stop")}
            title={t("keys.stop")}
            className="flex size-7 shrink-0 items-center justify-center rounded-full bg-primary text-primary-foreground transition-colors hover:bg-primary/85 disabled:opacity-40"
          >
            {stopping ? (
              <Loader2Icon className="size-3.5 animate-spin" />
            ) : (
              <SquareIcon className="size-2.5 fill-current" />
            )}
          </button>
        ) : (
          <button
            type="button"
            disabled={!canSend}
            onClick={() => void send()}
            aria-label={t("cb.send")}
            title={t("cb.send")}
            className="flex size-7 shrink-0 items-center justify-center rounded-full bg-primary text-primary-foreground transition-colors hover:bg-primary/85 disabled:bg-text-tertiary disabled:text-card"
          >
            {sending ? (
              <Loader2Icon className="size-3.5 animate-spin" />
            ) : (
              <ArrowUpIcon className="size-3.5" strokeWidth={2.4} />
            )}
          </button>
        )}
      </div>
    </div>
  );

  if (variant === "full") {
    return (
      <div className="shrink-0 pb-4">
        <div className="moc-chat-column rounded-[22px] bg-[var(--composer-tray)] p-1.5">{card}</div>
      </div>
    );
  }

  return <div className="shrink-0 p-2.5 pt-1">{card}</div>;
}
