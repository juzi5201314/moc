// AI 伴随光标、目标元素柔光选框、自动防裁剪意图胶囊与底部接管/停止浮动控制条。
import {
  ArrowDownIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  ArrowUpIcon,
  HandIcon,
  KeyboardIcon,
  Loader2Icon,
  SquareIcon,
} from "lucide-react";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type {
  BrowserActionHint,
  BrowserCursorState,
  BrowserPageTheme,
  BrowserScrollDirection,
} from "@/protocol/types";

type AgentCursorOverlayProps = {
  hint: BrowserActionHint | null;
  cursorState: BrowserCursorState;
  lastActionLabel: string | null;
  agentBusy: boolean;
  pageTheme: BrowserPageTheme;
  clickSeq: number;
  scrollDirection: BrowserScrollDirection | null;
  stepStartedAtMs: number | null;
  stageWidth: number;
  stageHeight: number;
  offsetLeft: number;
  offsetTop: number;
  displayWidth: number;
  displayHeight: number;
  scale: number;
  onTakeover: () => void;
  onStopAgent: () => void;
};

function ScrollArrow({ dir }: { dir: BrowserScrollDirection | null }) {
  switch (dir) {
    case "up":
      return <ArrowUpIcon className="size-3" />;
    case "left":
      return <ArrowLeftIcon className="size-3" />;
    case "right":
      return <ArrowRightIcon className="size-3" />;
    default:
      return <ArrowDownIcon className="size-3" />;
  }
}

export function AgentCursorOverlay({
  hint,
  cursorState,
  lastActionLabel,
  agentBusy,
  pageTheme,
  clickSeq,
  scrollDirection,
  stepStartedAtMs,
  stageWidth,
  stageHeight,
  offsetLeft,
  offsetTop,
  displayWidth,
  displayHeight,
  scale,
  onTakeover,
  onStopAgent,
}: AgentCursorOverlayProps) {
  const t = useT();
  const [elapsedSecs, setElapsedSecs] = useState(0);
  const [rippleKey, setRippleKey] = useState(0);

  // 点击序号变化时触发双环波纹动效。
  useEffect(() => {
    if (clickSeq > 0) setRippleKey(clickSeq);
  }, [clickSeq]);

  // AI 连续操作超过 6 秒后在意图胶囊中展示轻量耗时读数。
  useEffect(() => {
    if (!agentBusy || !stepStartedAtMs) {
      setElapsedSecs(0);
      return;
    }
    const update = () => {
      const secs = Math.max(0, Math.floor((Date.now() - stepStartedAtMs) / 1000));
      setElapsedSecs(secs);
    };
    update();
    const timer = setInterval(update, 1000);
    return () => clearInterval(timer);
  }, [agentBusy, stepStartedAtMs]);

  const effectiveState = hint?.cursor_state ?? cursorState;
  const label = hint?.label || lastActionLabel || (agentBusy ? t("br.mode_agent") : "");
  const effectiveTheme = hint?.page_theme ?? pageTheme;
  const effectiveScrollDir = hint?.scroll_direction ?? scrollDirection;

  // 若无坐标则停驻在画布中央偏上位置，确保思考/导航时仍能平滑过渡。
  const hasCoords = hint?.x != null && hint?.y != null;
  const rawCx = hasCoords
    ? offsetLeft + ((hint.x ?? 0) + (hint.width ?? 0) / 2) * scale
    : offsetLeft + displayWidth * 0.5;
  const rawCy = hasCoords
    ? offsetTop + ((hint.y ?? 0) + (hint.height ?? 0) / 2) * scale
    : offsetTop + displayHeight * 0.42;

  const cx = Math.max(offsetLeft + 12, Math.min(offsetLeft + displayWidth - 12, rawCx));
  const cy = Math.max(offsetTop + 12, Math.min(offsetTop + displayHeight - 12, rawCy));

  // 意图胶囊靠右/靠底自动翻转，绝不裁切出画布容器。
  const flipLeft = cx > stageWidth - 210;
  const flipTop = cy > stageHeight - 68;
  const isDarkPage = effectiveTheme === "dark";
  const showCursor = agentBusy || (hint !== null && effectiveState !== "idle");

  return (
    <div className="pointer-events-none absolute inset-0 overflow-hidden">
      {/* AI 操作中画布极克制边缘微光，区别于人工可交互态。 */}
      {agentBusy && (
        <div
          className="absolute border border-brand/25 transition-opacity duration-200"
          style={{
            left: offsetLeft,
            top: offsetTop,
            width: displayWidth,
            height: displayHeight,
          }}
        />
      )}

      {/* 目标元素柔光选框 */}
      {showCursor && hasCoords && (hint.width ?? 0) > 2 && (hint.height ?? 0) > 2 && (
        <div
          className="absolute rounded-sm border border-brand/55 bg-brand/8 transition-all duration-200"
          style={{
            left: offsetLeft + (hint.x ?? 0) * scale,
            top: offsetTop + (hint.y ?? 0) * scale,
            width: Math.max(4, (hint.width ?? 0) * scale),
            height: Math.max(4, (hint.height ?? 0) * scale),
          }}
        />
      )}

      {/* 平滑滑行 AI 伴随光标 + 语义状态徽章 + 自动翻转意图胶囊 */}
      {showCursor && (
        <div
          className="moc-browser-cursor absolute top-0 left-0"
          style={{ transform: `translate3d(${cx}px, ${cy}px, 0)` }}
        >
          {/* 点击扩散双波纹 */}
          {rippleKey > 0 && effectiveState === "clicking" && (
            <div key={rippleKey} className="pointer-events-none absolute top-0 left-0">
              <span className="moc-browser-ripple absolute size-6 rounded-full border border-brand/70" />
              <span className="moc-browser-ripple-delayed absolute size-6 rounded-full border border-brand/45" />
            </div>
          )}

          {/* 自适应明暗页面对比度光标箭头 */}
          <svg
            width="20"
            height="20"
            viewBox="0 0 20 20"
            aria-hidden="true"
            className={cn(
              "-translate-x-0.5 -translate-y-0.5 transition-transform duration-150",
              effectiveState === "clicking" && "scale-90",
            )}
          >
            <path
              d="M3 2.5L16.5 9.2L10.3 11.1L7.8 17.2L3 2.5Z"
              fill={isDarkPage ? "#fafafa" : "#171717"}
              stroke={isDarkPage ? "#171717" : "#ffffff"}
              strokeWidth="1.5"
              strokeLinejoin="round"
            />
          </svg>

          {/* 意图胶囊（含语义图标与耗时） */}
          {label && (
            <div
              className={cn(
                "absolute flex max-w-52 items-center gap-1.5 rounded-full bg-popover/95 px-2.5 py-1 text-2xs font-medium text-popover-foreground shadow-[var(--elevation-popover)] backdrop-blur-sm",
                flipLeft ? "right-2" : "left-4",
                flipTop ? "bottom-3" : "top-4",
              )}
            >
              {effectiveState === "typing" ? (
                <KeyboardIcon className="size-3 shrink-0 text-brand" />
              ) : effectiveState === "scrolling" ? (
                <span className="shrink-0 text-brand">
                  <ScrollArrow dir={effectiveScrollDir} />
                </span>
              ) : effectiveState === "thinking" || effectiveState === "browsing" ? (
                <Loader2Icon className="size-3 shrink-0 text-brand motion-safe:animate-spin" />
              ) : (
                <span className="size-1.5 shrink-0 rounded-full bg-brand" />
              )}
              <span className="truncate">{label}</span>
              {elapsedSecs >= 6 && (
                <span className="shrink-0 text-text-tertiary tabular-nums">· {elapsedSecs}s</span>
              )}
            </div>
          )}
        </div>
      )}

      {/* AI 运行时底部居中悬浮快捷控制胶囊：Take over（暂停移交）与 Stop（停止子代理并接管） */}
      {agentBusy && (
        <div className="pointer-events-auto absolute bottom-3 left-1/2 flex -translate-x-1/2 items-center gap-1 rounded-full bg-popover/95 p-1 shadow-[var(--elevation-popover)] backdrop-blur-sm">
          <Button size="xs" variant="secondary" className="rounded-full" onClick={onTakeover}>
            <HandIcon className="size-3" />
            {t("br.takeover")}
          </Button>
          <Button size="xs" variant="destructive" className="rounded-full" onClick={onStopAgent}>
            <SquareIcon className="size-3" />
            {t("br.stop_agent")}
          </Button>
        </div>
      )}
    </div>
  );
}
