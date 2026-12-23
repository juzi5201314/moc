"use client";

import type { UIMessage } from "ai";
import { ArrowDownIcon, DownloadIcon } from "lucide-react";
import type { ComponentProps } from "react";
import { useCallback } from "react";
import {
  StickToBottom,
  type StickToBottomContext,
  useStickToBottomContext,
} from "@/components/ai-elements/stick-to-bottom";
import { FadePresence } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";

export { type StickToBottomContext, useStickToBottomContext };

export type ConversationProps = ComponentProps<typeof StickToBottom>;

export const Conversation = ({ className, ...props }: ConversationProps) => (
  <StickToBottom
    className={cn("relative isolate flex-1 overflow-y-hidden", className)}
    initial="instant"
    resize="smooth"
    role="log"
    {...props}
  />
);

export type ConversationContentProps = ComponentProps<typeof StickToBottom.Content>;

export const ConversationContent = ({
  className,
  scrollClassName,
  ...props
}: ConversationContentProps) => (
  <StickToBottom.Content
    className={cn("flex flex-col gap-8 p-4", className)}
    // DOM 创建即具备 overflow: auto（与 StickToBottom 兼容 handleWheel 的判断），
    // 保证子组件首帧 useLayoutEffect 写入 scrollTop 立即生效而非等到父组件补设样式。
    // 隔离正文层叠上下文，避免粘性标题及高层级卡片盖住滚动区外的浮动控件。
    scrollClassName={cn("isolate overflow-auto", scrollClassName)}
    {...props}
  />
);

export type ConversationEmptyStateProps = ComponentProps<"div"> & {
  title?: string;
  description?: string;
  icon?: React.ReactNode;
};

export const ConversationEmptyState = ({
  className,
  title = "No messages yet",
  description = "Start a conversation to see messages here",
  icon,
  children,
  ...props
}: ConversationEmptyStateProps) => (
  <div
    className={cn(
      "flex size-full flex-col items-center justify-center gap-3 p-8 text-center",
      className,
    )}
    {...props}
  >
    {children ?? (
      <>
        {icon && <div className="text-muted-foreground">{icon}</div>}
        <div className="space-y-1">
          <h3 className="font-medium text-sm">{title}</h3>
          {description && <p className="text-muted-foreground text-sm">{description}</p>}
        </div>
      </>
    )}
  </div>
);

export type ConversationScrollButtonProps = ComponentProps<typeof Button>;

export const ConversationScrollButton = ({
  className,
  ...props
}: ConversationScrollButtonProps) => {
  const { isAtBottom, scrollToBottom } = useStickToBottomContext();

  const handleScrollToBottom = useCallback(() => {
    scrollToBottom();
  }, [scrollToBottom]);

  return (
    <FadePresence
      show={!isAtBottom}
      y={6}
      scale={0.95}
      duration={0.16}
      exitDuration={0.12}
      // 动画容器本身是层叠上下文，层级必须设在这里。
      className="pointer-events-none absolute bottom-4 left-1/2 z-30 -translate-x-1/2"
    >
      <Button
        className={cn(
          "pointer-events-auto rounded-full bg-popover text-foreground shadow-[var(--elevation-popover)] hover:bg-accent",
          className,
        )}
        aria-label="Scroll to bottom"
        onClick={handleScrollToBottom}
        size="icon"
        type="button"
        variant="ghost"
        {...props}
      >
        <ArrowDownIcon className="size-4" />
      </Button>
    </FadePresence>
  );
};

const getMessageText = (message: UIMessage): string =>
  message.parts
    .filter((part) => part.type === "text")
    .map((part) => part.text)
    .join("");

export type ConversationDownloadProps = Omit<ComponentProps<typeof Button>, "onClick"> & {
  messages: UIMessage[];
  filename?: string;
  formatMessage?: (message: UIMessage, index: number) => string;
};

const defaultFormatMessage = (message: UIMessage): string => {
  const roleLabel = message.role.charAt(0).toUpperCase() + message.role.slice(1);
  return `**${roleLabel}:** ${getMessageText(message)}`;
};

export const messagesToMarkdown = (
  messages: UIMessage[],
  formatMessage: (message: UIMessage, index: number) => string = defaultFormatMessage,
): string => messages.map((msg, i) => formatMessage(msg, i)).join("\n\n");

export const ConversationDownload = ({
  messages,
  filename = "conversation.md",
  formatMessage = defaultFormatMessage,
  className,
  children,
  ...props
}: ConversationDownloadProps) => {
  const handleDownload = useCallback(() => {
    const markdown = messagesToMarkdown(messages, formatMessage);
    const blob = new Blob([markdown], { type: "text/markdown" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = filename;
    document.body.append(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(url);
  }, [messages, filename, formatMessage]);

  return (
    <Button
      className={cn(
        "absolute top-4 right-4 rounded-full bg-popover text-foreground shadow-[var(--elevation-popover)] hover:bg-accent",
        className,
      )}
      onClick={handleDownload}
      size="icon"
      type="button"
      variant="ghost"
      {...props}
    >
      {children ?? <DownloadIcon className="size-4" />}
    </Button>
  );
};
