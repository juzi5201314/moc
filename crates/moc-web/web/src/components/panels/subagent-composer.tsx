// 子代理消息输入框：侧面板与 Full View 共用，走 `agent/message`（`from_user: true`）
// 实现运行中注入收件箱、空闲态唤醒新一轮，并遵守只读、归档及 sidekick 门控。

import { ArrowUpIcon, Loader2Icon, LockIcon, SquareIcon } from "lucide-react";
import { useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { AGENT_STATUS_STYLE, isManagedSubagent, isSubagentActive } from "@/lib/subagents";
import { useTouchInput } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { AgentMessageResult } from "@/protocol/types";
import { requestThreadFollow } from "@/store/thread-scroll";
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
  const touch = useTouchInput();
  const parentReadOnly = useTranscript((state) =>
    Boolean(state.bySession[parentSessionId]?.readOnly),
  );
  const agentInfo = useTranscript((state) => state.bySession[parentSessionId]?.agents[agentId]);
  const childRunning = useTranscript((state) => Boolean(state.bySession[agentId]?.running));
  const swarm = useTranscript((state) => Boolean(state.bySession[agentId]?.swarm));
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  const active = isSubagentActive(agentInfo?.status, childRunning);
  const statusStyle = agentInfo ? AGENT_STATUS_STYLE[agentInfo.status] : null;
  const actionLabel = active ? t("ag.inject") : t("ag.wake");
  let blockedReason: string | null = null;
  if (swarm || agentInfo?.preset?.startsWith("swarm-")) {
    blockedReason = t("sw.via_coordinator");
  } else if (agentInfo?.preset === "plan-reviewer") {
    blockedReason = t("pr.managed");
  } else if (isManagedSubagent(agentInfo)) {
    blockedReason = t("boost.managed");
  } else if (agentInfo?.status === "archived") {
    blockedReason = t("ag.msg_archived");
  } else if (parentReadOnly) {
    blockedReason = t("ag.msg_readonly");
  } else if (agentInfo?.preset === "sidekick") {
    blockedReason = t("ag.msg_sidekick");
  }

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
    requestThreadFollow(agentId, variant === "panel");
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
          {variant === "full" && onEscapeEmpty && (
            <Button size="xs" variant="ghost" onClick={onEscapeEmpty}>
              {t("common.back")}
            </Button>
          )}
        </div>
      </div>
    );
  }

  const card = (
    <div
      className={cn(
        "flex items-end gap-1.5",
        variant === "full" ? "rounded-[16px] bg-card p-2 pl-3" : "rounded-xl bg-code p-1.5 pl-3",
      )}
    >
      <textarea
        ref={textareaRef}
        value={text}
        rows={1}
        enterKeyHint={touch ? "enter" : undefined}
        disabled={sending}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Escape" && !text && onEscapeEmpty) {
            event.preventDefault();
            onEscapeEmpty();
            return;
          }
          if (!touch && event.key === "Enter" && !event.shiftKey && !event.altKey) {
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
        ) : variant === "full" ? (
          <button
            type="button"
            disabled={!canSend}
            onClick={() => void send()}
            aria-label={actionLabel}
            title={actionLabel}
            className="inline-flex h-7 shrink-0 items-center gap-1 rounded-full bg-primary px-3 text-xs font-medium text-primary-foreground transition-colors hover:bg-primary/85 disabled:bg-text-tertiary disabled:text-card"
          >
            {sending ? <Loader2Icon className="size-3.5 animate-spin" /> : actionLabel}
          </button>
        ) : (
          <button
            type="button"
            disabled={!canSend}
            onClick={() => void send()}
            aria-label={actionLabel}
            title={actionLabel}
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
        <div className="moc-chat-column rounded-[22px] bg-[var(--composer-tray)] p-1.5">
          <div className="flex h-7 items-center justify-between gap-2 px-3 text-xs text-muted-foreground">
            <span className="flex min-w-0 items-center gap-2">
              {statusStyle && (
                <span className={cn("size-1.5 shrink-0 rounded-full", statusStyle.dot)} />
              )}
              <span className="truncate">{active ? t("ag.inject_hint") : t("ag.wake_hint")}</span>
            </span>
            {onEscapeEmpty && (
              <span className="shrink-0 font-mono text-2xs text-text-tertiary">Esc</span>
            )}
          </div>
          {card}
        </div>
      </div>
    );
  }

  return <div className="shrink-0 p-2.5 pt-1">{card}</div>;
}
