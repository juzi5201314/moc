// 对话流：用户气泡 + 助手轮次（按时间排列的思考/工具/正文片段）+ 末尾的授权卡片。
// 进行中只展开活跃工作段；回复结束后按用户消息划分自动折叠的范围。

import {
  elementScroll,
  observeElementOffset,
  observeElementRect,
  useVirtualizer,
} from "@tanstack/react-virtual";
import {
  AlertTriangleIcon,
  CheckIcon,
  ChevronRightIcon,
  CircleXIcon,
  CopyIcon,
  GitForkIcon,
  ListChecksIcon,
  Loader2Icon,
  PencilIcon,
  PlayIcon,
  RotateCcwIcon,
} from "lucide-react";
import { useReducedMotion } from "motion/react";
import {
  type MouseEvent,
  memo,
  type ReactElement,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import { useShallow } from "zustand/react/shallow";
import {
  Attachment,
  AttachmentInfo,
  AttachmentPreview,
  Attachments,
} from "@/components/ai-elements/attachments";
import {
  Conversation,
  ConversationContent,
  ConversationScrollButton,
  type StickToBottomContext,
  useStickToBottomContext,
} from "@/components/ai-elements/conversation";
import { MessageResponse } from "@/components/ai-elements/message";
import { WIDGET_INTERACTIVE_GROW_EVENT } from "@/components/ai-elements/widget-events";
import {
  ActivityGroup,
  childCount,
  JobNoticeGroup,
  toggleKeepingHeader,
  turnDiffTotal,
} from "@/components/chat/activity";
import { HistoryAnchor, settlePrepend } from "@/components/chat/history-anchor";
import {
  FullHistoryText,
  FullHistoryTool,
  HistoryReadStatus,
  HistoryTurnWithNotes,
  HistoryWorkContent,
  hasDeferredTool,
  readBodyText,
  readWorkTexts,
  useHistoryEntry,
} from "@/components/chat/history-content";
import { HistoryLoader } from "@/components/chat/history-loader";
import { HistoryWindow } from "@/components/chat/history-window";
import { ImagePreview } from "@/components/chat/image-preview-dialog";
import { FOLD_HEIGHT_LIMIT, FoldPanel, LiveFocusLabel } from "@/components/chat/live-focus-label";
import { CompactionDivider, NoteBlockCard } from "@/components/chat/note-block";
import { PlanFeedbackBody, PREVIEW_NOTES } from "@/components/chat/plan-feedback";
import { RefText } from "@/components/chat/ref-text";
import { PermissionCard } from "@/components/chat/requests";
import { ThreadViewport, ThreadWindow, useThreadRowState } from "@/components/chat/thread-window";
import { CopyButton } from "@/components/chat/tool-views";
import { TurnRail } from "@/components/chat/turn-rail";
import { YieldCard } from "@/components/chat/yield-card";
import { IconButton } from "@/components/common/icon-button";
import { MarkdownOutline } from "@/components/common/markdown-outline";
import { ChatReadingArea, useReadingArea } from "@/components/common/markdown-reader";
import { ReadingSelection } from "@/components/common/markdown-selection";
import { useDelayedFlag } from "@/components/common/motion";
import { DiffStat, diffStats } from "@/components/panels/diff-file";
import { ReviewConclusion, reviewRunning } from "@/components/plan/plan-review-status";
import { BeeSprite } from "@/components/swarm/bees";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { FileTypeIcon, RefKindIcon } from "@/lib/file-icon";
import { clockTime, formatDuration as formatElapsed } from "@/lib/format";
import { TURNS_PER_PAGE } from "@/lib/history-window";
import { t, useT } from "@/lib/i18n";
import { imageSrc, messageImageTarget } from "@/lib/image-attachments";
import { modelName } from "@/lib/models";
import { PLAN_STATUS_META } from "@/lib/plan-annotation";
import { parsePlanFeedback, planFeedbackTitle } from "@/lib/plan-feedback";
import { isSubagentActive, subagentDurationMs } from "@/lib/subagents";
import {
  type Block,
  finishLabel,
  incompleteNoticeInfo,
  messageImageNumbers,
  messageImages,
  messageText,
  type SessionView,
} from "@/lib/transcript-model";
import { assistantTurnForkEntryId, formatDuration, type Segment, type Turn } from "@/lib/turn";
import {
  findNearestHistoryRailIndex,
  type HistoryRail,
  mergeTurnRailItems,
  type ResolveRailIndex,
  type TurnRailItem,
  turnRailAnchorKey,
} from "@/lib/turn-rail";
import { historyWorkParts, type TurnPart, turnTimeline, type WorkRun } from "@/lib/turn-timeline";
import { cn } from "@/lib/utils";
import { useWindowAwareNow } from "@/lib/window-activity";
import type { HistoryWork, ImageSource, PermissionRequestParams } from "@/protocol/types";
import { dismissDegradationNotice, retrySession } from "@/store/actions";
import { useComposer } from "@/store/composer";
import { useConnection } from "@/store/connection";
import { openFile, revealDir } from "@/store/files";
import { watchHistory } from "@/store/history-view";
import { forkSession, redo, rewind } from "@/store/lifecycle";
import { usePanel } from "@/store/panel";
import { selectPlanDraftCount, usePlanReview } from "@/store/plan-review";
import { usePrefs } from "@/store/prefs";
import { useSubscriptions } from "@/store/subscriptions";
import {
  FALLBACK_VIEWPORT_HEIGHT,
  getThreadScroll,
  resolveInitialScrollOffset,
  saveThreadScroll,
  type ThreadScrollSnapshot,
  threadWindowMemory,
} from "@/store/thread-scroll";
import { useTranscript } from "@/store/transcript";
import {
  getTurn,
  useLastDialogueTurnId,
  useLiveFocus,
  useLiveUserTurns,
  useTurn,
  useTurnIds,
} from "@/store/turns";

const EMPTY_PERMISSIONS: PermissionRequestParams[] = [];
/** 用户消息超过这么多字符或行数时默认折叠。 */
const CLAMP_CHARS = 700;
const CLAMP_LINES = 14;
/** 首次显示或恢复前台后，先直接吸收虚拟行实测和图片解码引起的高度变化。 */
const SCROLL_SETTLE_MS = 350;
/** 离开会话时距底部不超过该像素即视为贴底，切回时直接贴底。 */
const AT_BOTTOM_THRESHOLD_PX = 8;
/** 流式增长追底弹簧：严格临界阻尼（无过冲），约 160ms 稳定，与活动行 180ms 展开节拍一致。 */
const STREAM_RESIZE_SPRING = { damping: 0.45, stiffness: 0.1, mass: 1 } as const;

type RewindTarget = {
  sessionId: string;
  entryId: string;
  text: string;
  confirm: boolean;
};

type ForkTarget = {
  sessionId: string;
  entryId: string;
};

type TurnContext = {
  sessionId: string;
  parentSessionId?: string | null;
  compact: boolean;
  readOnly: boolean;
  running: boolean;
  forking: boolean;
  widgets: boolean;
  sketches: boolean;
  onRewind: (target: RewindTarget) => void;
  onFork: (target: ForkTarget) => void;
};

function findRailAnchor(scroller: HTMLElement, key: string): HTMLElement | null {
  for (const node of scroller.querySelectorAll<HTMLElement>("[data-turn-rail-key]")) {
    if (node.dataset.turnRailKey === key) return node;
  }
  return null;
}

function flashRailTarget(section: HTMLElement): void {
  const target = section.querySelector<HTMLElement>("[data-turn-rail-bubble]") ?? section;
  target.classList.remove("moc-jump-flash");
  void target.offsetWidth;
  target.classList.add("moc-jump-flash");
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 回退后给一个「撤销」入口：core 把截掉的尾部留在内存里，`session/redo` 能原样接回。 */
function rewindTo(sessionId: string, entryId: string, restoreText?: string): Promise<void> {
  return rewind(sessionId, entryId, restoreText)
    .then((redoId) => {
      toast(t("th.rewound"), {
        description: t("th.rewound_desc"),
        action: redoId
          ? {
              label: t("th.undo"),
              onClick: () =>
                void redo(sessionId, redoId)
                  .then(() => {
                    const composer = useComposer.getState();
                    if (
                      restoreText !== undefined &&
                      composer.drafts[sessionId]?.text === restoreText
                    ) {
                      composer.clearDraft(sessionId);
                    }
                    toast.success(t("th.restored"));
                  })
                  .catch((error) => toast.error(t("th.undo_failed", { error: errorText(error) }))),
            }
          : undefined,
      });
    })
    .catch((error) => {
      toast.error(t("th.rewind_failed", { error: errorText(error) }));
    });
}

function useNow(active: boolean): number {
  return useWindowAwareNow(active);
}

function copy(text: string, message: string) {
  void navigator.clipboard.writeText(text);
  toast.success(message);
}

function copyMessage(
  sessionId: string,
  blocks: readonly Extract<Block, { kind: "user" | "text" }>[],
  message: string,
  work?: HistoryWork,
) {
  const forCopy = (text: string) =>
    blocks[0]?.kind === "user" ? (parsePlanFeedback(text)?.text ?? text) : text;
  if (!work?.has_text && blocks.every((block) => !block.history)) {
    copy(forCopy(blocks.map((block) => block.text).join("\n\n")), message);
    return;
  }
  const text = (async () => {
    const earlier = work?.has_text ? await readWorkTexts(sessionId, work) : [];
    const texts = await Promise.all(
      [...earlier, ...blocks].map((block) => readBodyText(sessionId, block)),
    );
    return forCopy(texts.join("\n\n"));
  })();
  const writeText = () => text.then((value) => navigator.clipboard.writeText(value));
  // 全文要先异步读取；在点击的同步阶段就交出延迟内容的剪贴板项，Safari 才认这次用户操作。
  const written =
    typeof ClipboardItem === "undefined" || typeof navigator.clipboard?.write !== "function"
      ? writeText()
      : navigator.clipboard
          .write([
            new ClipboardItem({
              "text/plain": text.then((value) => new Blob([value], { type: "text/plain" })),
            }),
          ])
          .catch(writeText);
  void written.then(() => toast.success(message), showHistoryError);
}

function showHistoryError(error: unknown) {
  toast.error(t("th.history_failed", { error: errorText(error) }));
}

function useBodyExpansion(block: Extract<Block, { kind: "user" }>, sessionId: string) {
  const [expanded, setExpanded] = useThreadRowState<boolean>(`body:${block.id}`, false);
  // 省略的图片在消息可见时自动补回；截断的正文等用户展开再读。
  const wantFull = Boolean(block.omittedImages) || (expanded && Boolean(block.textOmitted));
  const reader = useHistoryEntry(sessionId, wantFull ? block.history?.id : undefined);
  const full = reader.entry;
  return {
    expanded,
    toggle: () => setExpanded(!expanded),
    text: full ? messageText(full.message) : block.text,
    images: full ? messageImages(full.message) : block.images,
    imageNumbers: full ? messageImageNumbers(full.message) : block.imageNumbers,
    imagesPending: full ? 0 : (block.omittedImages ?? 0),
    loading: expanded && Boolean(block.textOmitted) && !full,
    reader,
  };
}

function HistoricalText({
  block,
  sessionId,
  render,
}: {
  block: Extract<Block, { kind: "text" }>;
  sessionId: string;
  render: (text: string) => ReactNode;
}) {
  const t = useT();
  const [expanded, setExpanded] = useThreadRowState<boolean>(`body:${block.id}`, false);
  return (
    <div>
      {expanded && block.history ? (
        <FullHistoryText source={block.history} sessionId={sessionId} render={render} />
      ) : (
        render(block.text)
      )}
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
        className="mt-1 text-xs text-text-tertiary hover:text-foreground"
      >
        {t(expanded ? "th.collapse" : "th.expand")}
      </button>
    </div>
  );
}
export function ChatThread({
  sessionId,
  compact = false,
}: {
  sessionId: string;
  /** 侧面板等窄容器：收紧左右边距与轮次间距。 */
  compact?: boolean;
}) {
  const t = useT();
  const view = useTranscript(
    useShallow((state) => {
      const view = state.bySession[sessionId];
      return view
        ? {
            parentSessionId: view.info.parent_session_id,
            readOnly: view.readOnly,
            running: view.running,
            hasMore: view.hasMore,
            beforeEntryId: view.beforeEntryId,
            partialUserId: view.partialUserId,
            historyWindow: view.historyWindow,
            loadingOlder: view.loadingOlder,
            liveStartedAt: view.live?.startedAt,
          }
        : undefined;
    }),
  );
  const permissions = useTranscript((state) => state.permissions[sessionId]) ?? EMPTY_PERMISSIONS;
  const turnIds = useTurnIds(sessionId);
  const lastDialogueTurnId = useLastDialogueTurnId(sessionId);
  const widgets = usePrefs((state) => state.widgets);
  const sketches = usePrefs((state) => state.sketches);
  const [confirmRewind, setConfirmRewind] = useState<Omit<RewindTarget, "confirm"> | null>(null);
  const [rewinding, setRewinding] = useState(false);
  const rewindingRef = useRef(false);
  const [forking, setForking] = useState(false);
  const forkingRef = useRef(false);

  const runRewind = useCallback((target: Omit<RewindTarget, "confirm">) => {
    if (rewindingRef.current) return Promise.resolve();
    rewindingRef.current = true;
    setRewinding(true);
    return rewindTo(target.sessionId, target.entryId, target.text).finally(() => {
      rewindingRef.current = false;
      setRewinding(false);
    });
  }, []);

  const requestFork = useCallback(
    (target: ForkTarget) => {
      if (forkingRef.current) return;
      forkingRef.current = true;
      setForking(true);
      void forkSession(target.sessionId, { entryId: target.entryId })
        .then(() => {
          toast.success(t("th.forked"));
        })
        .catch((error) => {
          toast.error(t("th.fork_failed", { error: errorText(error) }));
        })
        .finally(() => {
          forkingRef.current = false;
          setForking(false);
        });
    },
    [t],
  );

  const requestRewind = useCallback(
    (target: RewindTarget) => {
      if (rewindingRef.current) return;
      if (target.confirm) {
        setConfirmRewind({
          sessionId: target.sessionId,
          entryId: target.entryId,
          text: target.text,
        });
        return;
      }
      void runRewind(target);
    },
    [runRewind],
  );

  useEffect(() => {
    if (!confirmRewind) return;
    if (
      confirmRewind.sessionId !== sessionId ||
      (!rewinding && (view?.running || view?.readOnly))
    ) {
      setConfirmRewind(null);
    }
  }, [confirmRewind, rewinding, sessionId, view?.readOnly, view?.running]);

  const context: TurnContext = useMemo(
    () => ({
      sessionId,
      parentSessionId: view?.parentSessionId,
      compact,
      readOnly: Boolean(view?.readOnly),
      running: Boolean(view?.running),
      forking,
      widgets,
      sketches,
      onRewind: requestRewind,
      onFork: requestFork,
    }),
    [
      sessionId,
      view?.parentSessionId,
      compact,
      view?.readOnly,
      view?.running,
      forking,
      widgets,
      sketches,
      requestRewind,
      requestFork,
    ],
  );
  if (!view) return null;

  const activeConfirm =
    confirmRewind && confirmRewind.sessionId === sessionId && !view.readOnly && !view.running
      ? confirmRewind
      : null;

  return (
    <div
      className={cn(
        "moc-chat-pane relative flex min-h-0 flex-1 overflow-hidden",
        compact && "moc-chat-pane-compact",
      )}
    >
      {/* key 按会话与布局模式重挂：重建虚拟器与贴底状态，并按快照还原上次阅读位置或直达底部。 */}
      <SessionConversation
        key={`${sessionId}:${compact ? "compact" : "full"}`}
        sessionId={sessionId}
        view={view}
        context={context}
        turnIds={turnIds}
        lastDialogueTurnId={lastDialogueTurnId}
        permissions={permissions}
        compact={compact}
      />
      <AlertDialog
        open={activeConfirm !== null}
        onOpenChange={(open) => !open && !rewinding && setConfirmRewind(null)}
      >
        <AlertDialogContent className="rounded-2xl border-0 shadow-[var(--elevation-dialog)]">
          <AlertDialogHeader>
            <AlertDialogTitle>{t("th.rewind_edit")}</AlertDialogTitle>
            <AlertDialogDescription>{t("th.rewind_confirm_desc")}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={rewinding}>{t("common.cancel")}</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              disabled={rewinding}
              onClick={(event) => {
                event.preventDefault();
                if (!activeConfirm || rewindingRef.current) return;
                void runRewind(activeConfirm).then(() => setConfirmRewind(null));
              }}
            >
              {t("th.rewind_confirm")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

type Row =
  | { kind: "history"; history: NonNullable<SessionView["historyWindow"]>; estimate: number }
  | { kind: "turn"; turnId: string; index: number; estimate: number }
  | { kind: "perm"; request: PermissionRequestParams; estimate: number };

function rowKey(row: Row): string {
  switch (row.kind) {
    case "history":
      return `history:${row.history.beforeId}`;
    case "turn":
      return `turn:${row.turnId}`;
    case "perm":
      return `perm:${row.request.request_id}`;
  }
}

/** 判断合并后的轮次是否仍包含旧续接轮的首块 ID，用于向前翻页跨页合并时保活虚拟行 key。 */
function turnContainsBlock(turn: Turn | undefined, blockId: string): boolean {
  if (!turn) return false;
  if (
    turn.id === blockId ||
    turn.user?.id === blockId ||
    turn.note?.id === blockId ||
    turn.footer?.id === blockId
  ) {
    return true;
  }
  return (
    turn.texts.some((block) => block.id === blockId) ||
    turn.activity.some((block) => block.id === blockId) ||
    turn.segments.some((segment) => segment.kind === "note" && segment.id === blockId)
  );
}

/** ChatThread 选择器取出的视图子集；只含渲染行需要的字段。 */
type RowsView = {
  hasMore: boolean;
  beforeEntryId?: string;
  partialUserId?: string;
  historyWindow?: SessionView["historyWindow"];
  loadingOlder: boolean;
  liveStartedAt?: number;
};

function alignThreadBottom({ scrollRef, state }: StickToBottomContext) {
  const el = scrollRef.current;
  if (!el || !state.isAtBottom || state.escapedFromLock || !el.clientHeight) return;
  const target = Math.max(0, el.scrollHeight - el.clientHeight);
  if (Math.abs(el.scrollTop - target) > 1) state.scrollTop = target;
}

function useThreadScrollRecovery(syncing: boolean) {
  const contextRef = useRef<StickToBottomContext>(null);
  const [settled, setSettled] = useState(false);
  useLayoutEffect(() => {
    let frame = 0;
    let timer = 0;
    const cancel = () => {
      cancelAnimationFrame(frame);
      window.clearTimeout(timer);
    };
    const pause = () => {
      cancel();
      setSettled(false);
    };
    const restore = () => {
      pause();
      if (document.hidden) return;
      // 后台暂停的弹簧可能先于 ResizeObserver 继续执行，不能等下一帧再对齐。
      if (contextRef.current) alignThreadBottom(contextRef.current);
      if (syncing || !document.hasFocus()) return;
      frame = requestAnimationFrame(() => {
        if (contextRef.current) alignThreadBottom(contextRef.current);
        timer = window.setTimeout(() => setSettled(true), SCROLL_SETTLE_MS);
      });
    };
    restore();
    document.addEventListener("visibilitychange", restore);
    window.addEventListener("blur", pause);
    window.addEventListener("focus", restore);
    window.addEventListener("pagehide", pause);
    window.addEventListener("pageshow", restore);
    return () => {
      cancel();
      document.removeEventListener("visibilitychange", restore);
      window.removeEventListener("blur", pause);
      window.removeEventListener("focus", restore);
      window.removeEventListener("pagehide", pause);
      window.removeEventListener("pageshow", restore);
    };
  }, [syncing]);
  return { contextRef, settled: settled && !syncing };
}

/** 按会话隔离滚动容器：切回时恢复上次阅读位置，首次或上次贴底时首帧直达底部而非从头滚动。 */
function SessionConversation({
  sessionId,
  view,
  context,
  turnIds,
  lastDialogueTurnId,
  permissions,
  compact,
}: {
  sessionId: string;
  view: RowsView;
  context: TurnContext;
  turnIds: readonly string[];
  lastDialogueTurnId?: string;
  permissions: readonly PermissionRequestParams[];
  compact: boolean;
}) {
  const [initialSnapshot] = useState<ThreadScrollSnapshot | undefined>(() =>
    getThreadScroll(sessionId, compact),
  );
  useLayoutEffect(() => watchHistory(sessionId), [sessionId]);
  const startAtBottom = !initialSnapshot || initialSnapshot.atBottom;
  // 缓存里的运行状态和末尾都可能过时。贴底挂载时等首个快照，阅读历史和原地重同步时保留视图。
  const syncing = useSubscriptions((state) => Boolean(state.syncing[sessionId]));
  const online = useConnection((state) => state.status === "online");
  const [waiting, setWaiting] = useState(() => startAtBottom && syncing && online);
  if (waiting && (!syncing || !online)) setWaiting(false);
  const showSpinner = useDelayedFlag(waiting);
  const { contextRef, settled } = useThreadScrollRecovery(syncing);
  const tailTurnId = turnIds[turnIds.length - 1];
  const [initialTail] = useState(() => ({ tailTurnId, permCount: permissions.length }));
  const reducedMotion = useReducedMotion();
  // 静态历史查看期间（含慢图/Mermaid 解码撑高）保持 instant 贴底，避免延迟触发平滑滚动；
  // 一旦进入运行态或底部追加新内容且度过首屏沉降，切回临界阻尼弹簧追随流式高度变化。
  const smoothResize =
    settled &&
    (context.running ||
      tailTurnId !== initialTail.tailTurnId ||
      permissions.length > initialTail.permCount);

  if (waiting) {
    return (
      <div className="flex flex-1 items-center justify-center" aria-busy="true">
        {showSpinner && (
          <Loader2Icon className="moc-fade-in size-5 animate-spin text-text-tertiary" />
        )}
      </div>
    );
  }

  return (
    <Conversation
      className="flex-1"
      contextRef={contextRef}
      initial={startAtBottom ? "instant" : false}
      resize={smoothResize && !reducedMotion ? STREAM_RESIZE_SPRING : "instant"}
    >
      <TranscriptRows
        sessionId={sessionId}
        view={view}
        context={context}
        turnIds={turnIds}
        lastDialogueTurnId={lastDialogueTurnId}
        permissions={permissions}
        compact={compact}
        initialSnapshot={initialSnapshot}
        startAtBottom={startAtBottom}
        settled={settled}
        smoothResize={smoothResize}
        reducedMotion={Boolean(reducedMotion)}
      />
      <ConversationScrollButton className="size-8 border-0 bg-popover text-muted-foreground shadow-[var(--elevation-popover)] hover:bg-popover hover:text-foreground dark:bg-popover" />
    </Conversation>
  );
}

/**
 * 虚拟化转写：只挂载视口附近的行。
 * 向上阅读、静默历史沉降与向前翻页（prepend）启用 anchorTo="end" 保持视口稳定；
 * 贴底流式输出时切回 anchorTo="start"，避免 virtualizer 在 resizeItem 里同步硬跳 scrollTop
 * 架空 stick-to-bottom 的平滑追随，从而消除旧工具流瞬间向上闪现。
 */
function TranscriptRows({
  sessionId,
  view,
  context,
  turnIds,
  lastDialogueTurnId,
  permissions,
  compact,
  initialSnapshot,
  startAtBottom,
  settled,
  smoothResize,
  reducedMotion,
}: {
  sessionId: string;
  view: RowsView;
  context: TurnContext;
  turnIds: readonly string[];
  lastDialogueTurnId?: string;
  permissions: readonly PermissionRequestParams[];
  compact: boolean;
  initialSnapshot?: ThreadScrollSnapshot;
  startAtBottom: boolean;
  settled: boolean;
  smoothResize: boolean;
  reducedMotion: boolean;
}) {
  const stick = useStickToBottomContext();
  const {
    contentRef,
    scrollRef,
    scrollToBottom,
    stopScroll,
    state: stickState,
    isAtBottom,
  } = stick;
  const sizeContainerRef = useRef<HTMLDivElement>(null);
  const syncOffsetRef = useRef<((offset: number, isScrolling: boolean) => void) | null>(null);
  const syncScrollListenersRef = useRef(new Set<() => void>());
  const syncScrollPosition = useCallback((el: HTMLElement) => {
    if (el.clientHeight <= 0 || el.scrollHeight <= 0) return;
    syncOffsetRef.current?.(el.scrollTop, false);
    for (const listener of syncScrollListenersRef.current) listener();
  }, []);
  const viewport = useMemo(
    () => ({
      scroller: () => scrollRef.current,
      content: () => contentRef.current,
      atBottom: () => stickState.isAtBottom && !stickState.escapedFromLock,
      adjust: (top: number) => {
        stickState.scrollTop = top;
      },
      subscribeSyncScroll: (listener: () => void) => {
        syncScrollListenersRef.current.add(listener);
        return () => {
          syncScrollListenersRef.current.delete(listener);
        };
      },
      memory: threadWindowMemory(sessionId, compact),
    }),
    [scrollRef, contentRef, stickState, sessionId, compact],
  );
  // 点开折叠的那一刻暂停虚拟器的末尾锚定，见 keepViewOnExpand。
  const [anchorEnd, setAnchorEnd] = useState(true);
  const firstTurnId = turnIds[0];
  const prevTurnIdsRef = useRef<readonly string[]>(turnIds);
  // 历史分页若把同一轮切在两页边界，前插旧页后首轮会因补齐前置块而换 id；
  // 保活该轮在本次挂载期内的虚拟行 key，避免虚拟器丢掉实测高度缓存并误触发大幅回跳；
  // 无独立提问的续接轮按前插行高度补偿，直到嵌套列表测量稳定。
  const turnKeyAliasRef = useRef(new Map<string, string>());
  const mergedPrepend = useRef<{ key: string; resized: boolean; endGap?: number } | null>(null);
  const prevTurnIds = prevTurnIdsRef.current;
  const prevFirstTurnId = prevTurnIds[0];
  if (
    prevFirstTurnId !== undefined &&
    firstTurnId !== prevFirstTurnId &&
    !turnIds.includes(prevFirstTurnId)
  ) {
    const nextTurnId = prevTurnIds[1];
    const candidateIndex =
      nextTurnId !== undefined ? turnIds.indexOf(nextTurnId) - 1 : turnIds.length - 1;
    const candidateId = candidateIndex >= 0 ? turnIds[candidateIndex] : undefined;
    if (
      candidateId !== undefined &&
      turnContainsBlock(getTurn(sessionId, candidateId), prevFirstTurnId)
    ) {
      const canonical = turnKeyAliasRef.current.get(prevFirstTurnId) ?? prevFirstTurnId;
      turnKeyAliasRef.current.set(candidateId, canonical);
      mergedPrepend.current = { key: `turn:${canonical}`, resized: false };
    }
  }
  const prepending = view.loadingOlder || prevFirstTurnId !== firstTurnId;
  const useEndAnchor = anchorEnd && (prepending || !(smoothResize && isAtBottom));
  const gap = compact ? 20 : 32;
  // 加载入口一旦出现就保留留白，最后一页仅补齐首轮时也不会因入口消失而移动正文。
  const topLoader = view.hasMore && !view.partialUserId;
  const [historyHeaderHeight, setHistoryHeaderHeight] = useState(() => (topLoader ? 40 + gap : 0));
  if (topLoader && historyHeaderHeight === 0) setHistoryHeaderHeight(40 + gap);
  const paddingStart = (compact ? 16 : 32) + historyHeaderHeight;
  const paddingEnd = compact ? 32 : 64;
  const rows = useMemo<Row[]>(() => {
    const rows: Row[] = [];
    const history = view.historyWindow;
    if (history) {
      const saved = viewport.memory.history;
      const height =
        saved?.beforeId === history.beforeId ? saved.heights.total : history.count * (240 + gap);
      rows.push({ kind: "history", history, estimate: height - gap });
    }
    turnIds.forEach((turnId, index) => {
      rows.push({ kind: "turn", turnId, index, estimate: 240 });
    });
    for (const request of permissions) rows.push({ kind: "perm", request, estimate: 160 });
    return rows;
  }, [turnIds, permissions, view.historyWindow, viewport.memory, gap]);
  const getItemKey = useCallback(
    (index: number) => {
      const row = rows[index];
      return row.kind === "turn"
        ? `turn:${turnKeyAliasRef.current.get(row.turnId) ?? row.turnId}`
        : rowKey(row);
    },
    [rows],
  );

  const [initialOffset] = useState(() =>
    resolveInitialScrollOffset(
      rows.map((row) => ({ key: rowKey(row), estimate: row.estimate })),
      initialSnapshot,
      { gap, paddingStart, paddingEnd },
    ),
  );

  // 声明在 useVirtualizer 之前：卸载时先于 virtualizer cleanup 与 DOM ref 置空同步采样真实滚动状态。
  const saveScrollRef = useRef<() => void>(() => {});
  useLayoutEffect(() => () => saveScrollRef.current(), []);

  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (index) => rows[index].estimate,
    getItemKey,
    initialOffset,
    initialMeasurementsCache: initialSnapshot?.measurements,
    anchorTo: useEndAnchor ? "end" : "start",
    // 每轮常包含长正文与代码块，前后各保留 2 轮即可覆盖多屏缓冲并控制滚屏峰值 DOM 规模。
    overscan: 2,
    useFlushSync: false,
    gap,
    paddingStart,
    paddingEnd,
    scrollToFn: (offset, options, instance) => {
      // useFlushSync 关闭时，ResizeObserver 触发的 scrollTop 补偿先于 React 提交新高度；
      // 同步更新外层高度避免浏览器按旧 totalSize 夹紧 scrollTop，导致内容短暂掉入 paddingEnd 再弹回。
      if (options.adjustments && sizeContainerRef.current) {
        sizeContainerRef.current.style.height = `${instance.getTotalSize()}px`;
      }
      elementScroll(offset, options, instance);
      const el = instance.scrollElement;
      if (el && options.behavior !== "smooth") {
        stickState.ignoreScrollToTop = el.scrollTop;
      }
    },
    observeElementOffset: (instance, cb) => {
      syncOffsetRef.current = cb;
      const unobserve = observeElementOffset(instance, cb);
      return () => {
        if (syncOffsetRef.current === cb) syncOffsetRef.current = null;
        unobserve?.();
      };
    },
    // jsdom 与尚未完成布局的容器都测得 0 高，此时 range=null 一行不挂；
    // 0 高时先给默认视口高度，真实尺寸到达后即被覆盖。
    observeElementRect: (instance, cb) =>
      observeElementRect(instance, (rect) =>
        cb(rect.height === 0 ? { ...rect, height: FALLBACK_VIEWPORT_HEIGHT } : rect),
      ),
  });

  // 向上滚动期间，完全位于视口顶缘之上的已测行若发生异步尺寸变化（如 Mermaid、图片、Widget），
  // 仍须同步补偿 scrollTop。滚动容器关闭原生 overflow-anchor，由虚拟器统一维护位置；
  // 跨视口顶缘的行仍不补偿（保持展开/流式向下生长）。
  virtualizer.shouldAdjustScrollPositionOnItemSizeChange = (item, delta, instance) => {
    const scrollOffset = instance.scrollOffset ?? 0;
    if (rows[item.index]?.kind === "history") return item.end <= scrollOffset;
    if (mergedPrepend.current?.key === String(item.key)) {
      const pending = mergedPrepend.current;
      pending.endGap ??= item.end - scrollOffset;
      pending.resized = true;
      return item.end + delta >= pending.endGap;
    }
    if (!instance.itemSizeCache.has(item.key)) {
      return item.start < scrollOffset;
    }
    return item.end <= scrollOffset;
  };

  useLayoutEffect(() => {
    prevTurnIdsRef.current = turnIds;
    const pending = mergedPrepend.current;
    const root = scrollRef.current;
    if (!pending || !root) return;
    return settlePrepend(
      root,
      () => {
        const resized = pending.resized;
        pending.resized = false;
        return resized;
      },
      () => {
        if (mergedPrepend.current === pending) mergedPrepend.current = null;
      },
    );
  }, [scrollRef, turnIds]);

  // 行高由 measureElement 逐行跟踪。容器改宽时调用 measure() 会清空实测值，列宽不变的行不会再上报。
  const totalSize = virtualizer.getTotalSize();
  const virtualItems = virtualizer.getVirtualItems();
  // 续接轮可能先缩成占位，浏览器夹紧 scrollTop 后单靠增量无法恢复原位。
  useLayoutEffect(() => {
    const pending = mergedPrepend.current;
    if (pending?.endGap === undefined) return;
    const item = virtualItems.find((row) => row.key === pending.key);
    const root = viewport.scroller();
    if (!item || !root) return;
    const target = item.end - pending.endGap;
    if (target >= 0 && Math.abs(target - root.scrollTop) > 1) viewport.adjust(target);
  }, [virtualItems, viewport]);

  // 非贴底恢复：首帧直接同步落位到上次阅读偏移，并经由 stickState 忽略本次程序定位。
  useLayoutEffect(() => {
    if (startAtBottom) return;
    const el = scrollRef.current;
    if (!el) return;
    if (Math.abs(el.scrollTop - initialOffset) > 1) {
      stickState.scrollTop = initialOffset;
    }
    syncScrollPosition(el);
  }, [startAtBottom, initialOffset, scrollRef, stickState, syncScrollPosition]);

  // 恢复后的实测高度可能分多次提交，按当前跟随状态对齐，并同步虚拟器与嵌套窗口的滚动位置，
  // 防止 ResizeObserver 先于异步 scroll 事件回调时用过期 scrollOffset 往回拽动视口。
  // biome-ignore lint/correctness/useExhaustiveDependencies: totalSize 变化时须在绘制前重新对齐
  useLayoutEffect(() => {
    if (settled) return;
    alignThreadBottom(stick);
    const el = scrollRef.current;
    if (el) syncScrollPosition(el);
  }, [settled, totalSize, stick, scrollRef, syncScrollPosition]);

  saveScrollRef.current = () => {
    const el = scrollRef.current;
    // 主舞台隐藏（如右侧检查面板最大化）时 clientHeight 为 0，跳过保存避免覆写有效快照。
    if (!el || el.clientHeight <= 0) return;
    const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
    const offset = el.scrollTop;
    const distanceFromBottom = maxScroll - offset;
    const atBottom =
      maxScroll <= 1 ||
      (stickState.isAtBottom && !stickState.escapedFromLock) ||
      distanceFromBottom <= AT_BOTTOM_THRESHOLD_PX;
    const anchor = !atBottom ? virtualizer.getVirtualItemForOffset(offset) : undefined;
    const aliases = turnKeyAliasRef.current;
    let remapKey: ((key: string) => string) | undefined;
    if (aliases.size > 0) {
      const reverse = new Map<string, string>();
      for (const turnId of turnIds) {
        const canonical = aliases.get(turnId);
        if (canonical) reverse.set(`turn:${canonical}`, `turn:${turnId}`);
      }
      if (reverse.size > 0) remapKey = (key) => reverse.get(key) ?? key;
    }
    const snapshotMeasurements = virtualizer.takeSnapshot();
    const measurements = remapKey
      ? snapshotMeasurements.map((item) => {
          const nextKey = remapKey(String(item.key));
          return nextKey === item.key ? item : { ...item, key: nextKey };
        })
      : snapshotMeasurements;
    // 运行中的末轮会在离开期间增高。贴底返回时让虚拟器同步实测它，不等下一帧的 ResizeObserver。
    if (atBottom && context.running && lastDialogueTurnId) {
      const key = `turn:${lastDialogueTurnId}`;
      const index = measurements.findLastIndex((item) => item.key === key);
      if (index >= 0) measurements.splice(index, 1);
    }
    const rawAnchorKey = anchor ? String(anchor.key) : undefined;
    saveThreadScroll(sessionId, compact, {
      atBottom,
      offset,
      anchorKey: rawAnchorKey && remapKey ? remapKey(rawAnchorKey) : rawAnchorKey,
      anchorDelta: anchor ? offset - anchor.start : undefined,
      viewportHeight: el.clientHeight,
      measurements,
    });
  };

  const prefetch = Math.max(1600, 2 * (virtualizer.scrollRect?.height ?? FALLBACK_VIEWPORT_HEIGHT));
  const [historyRail] = useState<HistoryRail>(() => ({ pages: new Map() }));
  const historyLoader = useMemo(
    () => <HistoryLoader sessionId={sessionId} loading={view.loadingOlder} prefetch={prefetch} />,
    [sessionId, view.loadingOlder, prefetch],
  );
  // 便签和独立命令也会占一行，但只有用户消息才开始新一轮。
  const lastUserIndex = useMemo(
    () => turnIds.findLastIndex((id) => getTurn(sessionId, id)?.user),
    [sessionId, turnIds],
  );
  const renderRow = (row: Row): ReactNode => {
    switch (row.kind) {
      case "history":
        return (
          <HistoryWindow
            sessionId={sessionId}
            history={row.history}
            gap={gap}
            origin={paddingStart}
            initialTop={scrollRef.current?.scrollTop ?? virtualizer.scrollOffset ?? initialOffset}
            rail={!compact && row.history.outline?.length ? historyRail : undefined}
            render={(turn, first) => (
              <TurnContent key={turn.id} turn={turn} first={first} last={false} context={context} />
            )}
          />
        );
      case "turn": {
        const isLastDialogue = row.turnId === lastDialogueTurnId;
        return (
          <TurnView
            turnId={row.turnId}
            first={row.index === 0 && !topLoader && !view.historyWindow}
            last={isLastDialogue}
            inLatestTurn={row.index >= lastUserIndex}
            liveStartedAt={isLastDialogue ? view.liveStartedAt : undefined}
            historyLoader={
              view.partialUserId &&
              getTurn(sessionId, row.turnId)?.user?.entryId === view.partialUserId
                ? historyLoader
                : null
            }
            context={context}
          />
        );
      }
      case "perm":
        return <PermissionCard sessionId={sessionId} request={row.request} />;
    }
  };

  // 点开折叠或 Widget 内交互变高时内容应向下展开。贴底时有两处会把光标下的内容顶出原位：stick-to-bottom 的
  // 跟随（解除后用户回到底部自动恢复）与虚拟器的末尾锚定（只在这次展开的测量期间改锚顶部，
  // 两帧后恢复，向前翻页仍按末尾锚定）。弹出菜单的触发器（aria-haspopup）不改变正文高度。
  const anchorFrame = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (anchorFrame.current !== null) cancelAnimationFrame(anchorFrame.current);
    },
    [],
  );
  const holdViewOnGrow = useCallback(() => {
    stopScroll();
    setAnchorEnd(false);
    if (anchorFrame.current !== null) cancelAnimationFrame(anchorFrame.current);
    anchorFrame.current = requestAnimationFrame(() => {
      anchorFrame.current = requestAnimationFrame(() => {
        anchorFrame.current = null;
        setAnchorEnd(true);
      });
    });
  }, [stopScroll]);
  const keepViewOnExpand = (event: MouseEvent) => {
    if (
      !(event.target instanceof Element) ||
      !event.target.closest(
        'button[aria-expanded="false"]:not([aria-haspopup], [data-md-toggle], [data-md-actions])',
      )
    ) {
      return;
    }
    holdViewOnGrow();
  };
  // Widget 的 iframe 在光标停留期间变高前派发该事件，点击捕获拿不到 iframe 内的交互。
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    el.addEventListener(WIDGET_INTERACTIVE_GROW_EVENT, holdViewOnGrow);
    return () => el.removeEventListener(WIDGET_INTERACTIVE_GROW_EVENT, holdViewOnGrow);
  }, [scrollRef, holdViewOnGrow]);

  const liveRailTurns = useLiveUserTurns(compact ? "" : sessionId);
  const railItems = useMemo(
    () => (compact ? [] : mergeTurnRailItems(view.historyWindow?.outline, liveRailTurns)),
    [compact, view.historyWindow?.outline, liveRailTurns],
  );
  const turnIdToRailIndex = useMemo(() => {
    const map = new Map<string, number>();
    for (let i = 0; i < railItems.length; i++) {
      const item = railItems[i];
      if (item.kind === "live") map.set(item.turnId, i);
    }
    return map;
  }, [railItems]);
  const railLookupRef = useRef({
    virtualizer,
    rows,
    railItems,
    turnIdToRailIndex,
  });
  railLookupRef.current = {
    virtualizer,
    rows,
    railItems,
    turnIdToRailIndex,
  };
  // 基于虚拟器缓存偏移与行高直接 O(log n) 定位当前轮次，避免滚屏帧内 querySelectorAll 与 getBoundingClientRect 强制回流。
  const resolveRailActiveIndex = useCallback<ResolveRailIndex>((probePx, historyIndexAt) => {
    const {
      virtualizer: v,
      rows: currentRows,
      railItems: items,
      turnIdToRailIndex: byTurn,
    } = railLookupRef.current;
    if (items.length <= 1) return items.length - 1;
    const scrollTop = v.scrollOffset;
    const viewportHeight = v.scrollRect?.height ?? 0;
    const totalSize = v.getTotalSize();
    if (scrollTop === null || viewportHeight <= 0 || totalSize <= 0) return null;
    const maxScroll = Math.max(0, totalSize - viewportHeight);
    if (maxScroll > 0 && maxScroll - scrollTop <= 12) return items.length - 1;

    const probeOffset = Math.max(0, scrollTop + probePx);
    const hit = v.getVirtualItemForOffset(probeOffset);
    if (!hit) return null;
    const row = currentRows[hit.index];
    if (!row) return null;
    if (row.kind === "perm") return items.length - 1;
    if (row.kind === "history") {
      const measured = historyIndexAt(Math.max(0, probeOffset - hit.start));
      if (measured !== null) return measured;
      if (row.history.count > 0 && hit.size > 0) {
        const ratio = Math.max(0, Math.min(0.999, (probeOffset - hit.start) / hit.size));
        const nearest = findNearestHistoryRailIndex(items, Math.floor(ratio * row.history.count));
        if (nearest >= 0) return nearest;
      }
      return 0;
    }
    const direct = byTurn.get(row.turnId);
    if (direct !== undefined) return direct;
    for (let i = hit.index - 1; i >= 0; i--) {
      const prev = currentRows[i];
      if (prev.kind === "turn") {
        const idx = byTurn.get(prev.turnId);
        if (idx !== undefined) return idx;
      } else if (prev.kind === "history") {
        const nearest = findNearestHistoryRailIndex(items, prev.history.count - 1);
        if (nearest >= 0) return nearest;
      }
    }
    for (let i = hit.index + 1; i < currentRows.length; i++) {
      const next = currentRows[i];
      if (next.kind === "turn") {
        const idx = byTurn.get(next.turnId);
        if (idx !== undefined) return idx;
      }
    }
    return null;
  }, []);
  const cancelJumpRef = useRef<(() => void) | null>(null);
  useEffect(() => () => cancelJumpRef.current?.(), []);
  const beginReading = useCallback(() => {
    cancelJumpRef.current?.();
    holdViewOnGrow();
  }, [holdViewOnGrow]);
  const readingArea = useReadingArea(scrollRef, beginReading, viewport.adjust);
  useLayoutEffect(() => {
    const { memory } = viewport;
    memory.followLatest = () => {
      cancelJumpRef.current?.();
      void scrollToBottom("instant");
    };
    return () => {
      memory.followLatest = undefined;
    };
  }, [viewport, scrollToBottom]);
  const jumpToRailItem = useCallback(
    (item: TurnRailItem) => {
      cancelJumpRef.current?.();
      cancelJumpRef.current = null;
      stopScroll();
      const scroller = scrollRef.current;
      if (!scroller) return;

      const alignTo = (anchor: HTMLElement, smooth: boolean) => {
        const delta = anchor.getBoundingClientRect().top - scroller.getBoundingClientRect().top;
        const targetTop = Math.max(0, scroller.scrollTop + delta - 20);
        if (smooth && !reducedMotion && typeof scroller.scrollTo === "function") {
          scroller.scrollTo({ top: targetTop, behavior: "smooth" });
        } else {
          stickState.scrollTop = targetTop;
          scroller.scrollTop = targetTop;
        }
      };

      const mounted = findRailAnchor(scroller, item.key);
      if (mounted) {
        alignTo(mounted, true);
        flashRailTarget(mounted);
        return;
      }

      if (item.kind === "live") {
        const rowIndex = rows.findIndex((row) => row.kind === "turn" && row.turnId === item.turnId);
        if (rowIndex >= 0) {
          virtualizer.scrollToIndex(rowIndex, { align: "start", behavior: "auto" });
        }
      } else {
        const page = Math.floor(item.turnOffset / TURNS_PER_PAGE);
        const slot = item.turnOffset % TURNS_PER_PAGE;
        const saved = viewport.memory.history;
        const heights =
          saved && saved.beforeId === view.historyWindow?.beforeId ? saved.heights : undefined;
        const approxTop = heights
          ? paddingStart + heights.top(page) + (slot / TURNS_PER_PAGE) * heights.size(page) - 20
          : paddingStart + item.turnOffset * (240 + gap) - 20;
        const clamped = Math.max(0, approxTop);
        stickState.scrollTop = clamped;
        scroller.scrollTop = clamped;
      }

      let active = true;
      let settleFrame: number | null = null;
      let observer: MutationObserver | null = null;
      const cleanup = () => {
        if (!active) return;
        active = false;
        window.clearTimeout(timeout);
        if (settleFrame !== null) cancelAnimationFrame(settleFrame);
        observer?.disconnect();
        scroller.removeEventListener("wheel", cleanup);
        scroller.removeEventListener("touchstart", cleanup);
        scroller.removeEventListener("pointerdown", cleanup);
        window.removeEventListener("keydown", cleanup);
        if (cancelJumpRef.current === cleanup) cancelJumpRef.current = null;
      };
      const tryLand = () => {
        if (!active) return;
        const anchor = findRailAnchor(scroller, item.key);
        if (!anchor) return;
        alignTo(anchor, false);
        if (settleFrame !== null) cancelAnimationFrame(settleFrame);
        settleFrame = requestAnimationFrame(() => {
          settleFrame = null;
          if (!active) return;
          const settledAnchor = findRailAnchor(scroller, item.key);
          if (settledAnchor) {
            alignTo(settledAnchor, false);
            flashRailTarget(settledAnchor);
          }
          cleanup();
        });
      };
      const timeout = window.setTimeout(cleanup, 3000);
      cancelJumpRef.current = cleanup;
      scroller.addEventListener("wheel", cleanup, { passive: true });
      scroller.addEventListener("touchstart", cleanup, { passive: true });
      scroller.addEventListener("pointerdown", cleanup, { passive: true });
      window.addEventListener("keydown", cleanup, { passive: true });
      const content = contentRef.current;
      if (content && typeof MutationObserver !== "undefined") {
        observer = new MutationObserver(tryLand);
        observer.observe(content, { childList: true, subtree: true });
      }
      settleFrame = requestAnimationFrame(tryLand);
    },
    [
      stopScroll,
      scrollRef,
      contentRef,
      reducedMotion,
      stickState,
      rows,
      virtualizer,
      viewport.memory,
      view.historyWindow?.beforeId,
      paddingStart,
      gap,
    ],
  );
  const readHistoryMemory = useCallback(() => {
    const saved = viewport.memory.history;
    return saved?.beforeId === view.historyWindow?.beforeId ? saved : undefined;
  }, [viewport.memory, view.historyWindow?.beforeId]);

  // 提前于 IntersectionObserver 的 prefetch 触发线挂载顶部哨兵（与 overscan 解耦），确保缩小 overscan 后仍能提前预取历史。
  const nearHistory = rows.length === 0 || virtualItems[0]?.start <= paddingStart + prefetch * 1.5;

  return (
    <>
      <ConversationContent
        className="moc-chat-column gap-0 p-0"
        scrollClassName="[overflow-anchor:none]"
        onClickCapture={keepViewOnExpand}
      >
        <ThreadViewport.Provider value={viewport}>
          <ChatReadingArea.Provider value={readingArea}>
            <HistoryAnchor
              cursor={view.partialUserId ? view.beforeEntryId : undefined}
              scroller={viewport.scroller}
              atBottom={viewport.atBottom}
              adjust={viewport.adjust}
            >
              <div ref={sizeContainerRef} style={{ height: totalSize, position: "relative" }}>
                {/* 按预渲染区的像素距离提前挂载，实际预取由观察器在滚动锚定后触发。 */}
                {topLoader && nearHistory && (
                  <div
                    className="absolute left-0 w-full"
                    style={{ top: paddingStart - historyHeaderHeight }}
                  >
                    {historyLoader}
                  </div>
                )}
                {/* 虚拟器只定位连续窗口的起点。轮次按文档流排布，换行或图表加载无需等测量就能推开下一轮。 */}
                <div
                  className="absolute left-0 flex w-full flex-col"
                  style={{ top: virtualItems[0]?.start, gap }}
                >
                  {virtualItems.map((item) => (
                    <div
                      key={item.key}
                      data-index={item.index}
                      ref={virtualizer.measureElement}
                      className="relative"
                    >
                      {renderRow(rows[item.index])}
                    </div>
                  ))}
                </div>
              </div>
            </HistoryAnchor>
          </ChatReadingArea.Provider>
        </ThreadViewport.Provider>
      </ConversationContent>
      {!compact && (
        <TurnRail
          items={railItems}
          scrollElement={viewport.scroller}
          contentElement={viewport.content}
          historyPaddingStart={paddingStart}
          historyMemory={readHistoryMemory}
          historyRail={historyRail}
          resolveActiveIndex={resolveRailActiveIndex}
          onJump={jumpToRailItem}
        />
      )}
      {!compact && <MarkdownOutline area={readingArea} chatContent={contentRef} />}
      <ReadingSelection area={readingArea} sessionId={sessionId} />
    </>
  );
}

type TurnProps = {
  first: boolean;
  last: boolean;
  inLatestTurn?: boolean;
  liveStartedAt?: number;
  historyLoader?: ReactNode;
  context: TurnContext;
};

const TurnView = memo(function TurnView({ turnId, ...props }: TurnProps & { turnId: string }) {
  const turn = useTurn(props.context.sessionId, turnId);
  return turn ? <TurnContent {...props} turn={turn} /> : null;
});

const TurnContent = memo(function TurnContent({
  turn,
  first,
  last,
  inLatestTurn = false,
  liveStartedAt,
  historyLoader,
  context,
}: TurnProps & { turn: Turn }) {
  if (turn.note) {
    return (
      <section className="flex flex-col">
        <NoteBlockCard sessionId={context.sessionId} block={turn.note} />
      </section>
    );
  }
  const live = last && context.running;
  // 仅当这条用户消息是末尾最后一条消息且其后无助手回复或工作块（例如刚发出即遇到上游错误）时免确认。
  const isLastMessage =
    last &&
    turn.texts.every((block) => !block.text.trim()) &&
    turn.activity.every((block) => block.kind === "status");
  // 子代理的首条任务指令来自父代理，以无框左引导线块自然融入对话流顶部，区分于人类用户的右侧气泡。
  const isInitialParentTask = Boolean(context.parentSessionId) && first;
  const annotatedWork = turn.segments.some((segment) => segment.kind === "note")
    ? turn.activity.find((block) => block.kind === "history-work")
    : undefined;
  const renderAssistant = (item: Turn) => (
    <AssistantTurn
      turn={item}
      last={last}
      inLatestTurn={inLatestTurn}
      live={live}
      liveStartedAt={liveStartedAt}
      context={context}
    />
  );
  // 虚拟化后不在视口附近的行根本不挂载，contentVisibility 的占位尺寸反而干扰测量。
  return (
    <section
      data-turn-rail-key={turn.user ? turnRailAnchorKey(turn) : undefined}
      className="flex flex-col gap-3"
    >
      {turn.user &&
        (isInitialParentTask ? (
          <InitialParentTask block={turn.user} context={context} />
        ) : (
          <UserMessage block={turn.user} requireConfirm={!isLastMessage} context={context} />
        ))}
      {historyLoader}
      {(turn.segments.length > 0 ||
        turn.texts.length > 0 ||
        Boolean(turn.footer) ||
        live ||
        (last && !context.running && Boolean(turn.user))) &&
        (annotatedWork ? (
          <HistoryTurnWithNotes
            turn={turn}
            work={annotatedWork.work}
            sessionId={context.sessionId}
            render={renderAssistant}
          />
        ) : (
          renderAssistant(turn)
        ))}
    </section>
  );
});

/**
 * 子代理首条来自父代理的初始任务：无框左引导线块自然融入对话流顶部，
 * 展示耗时与改动统计（不重复顶栏模型名），超长正文底部柔和渐隐并可就地展开。
 */
function InitialParentTask({
  block,
  context,
}: {
  block: Extract<Block, { kind: "user" }>;
  context: TurnContext;
}) {
  const t = useT();
  const body = useBodyExpansion(block, context.sessionId);
  const { expanded } = body;
  const [overflows, setOverflows] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);

  const agentInfo = useTranscript((state) =>
    context.parentSessionId
      ? state.bySession[context.parentSessionId]?.agents[context.sessionId]
      : undefined,
  );
  const diffs = useTranscript((state) => state.bySession[context.sessionId]?.diffs);
  const active = isSubagentActive(agentInfo?.status, context.running);
  const now = useNow(active);

  const diffTotal = useMemo(() => {
    let added = 0;
    let removed = 0;
    for (const record of diffs ?? []) {
      for (const file of record.diff.files) {
        const stat = diffStats(file);
        added += stat.added;
        removed += stat.removed;
      }
    }
    return { added, removed };
  }, [diffs]);

  const collapsedEm = context.compact ? 4.5 : 6.75;

  // biome-ignore lint/correctness/useExhaustiveDependencies: 正文文本变化时重新测量是否超出折叠高度
  useLayoutEffect(() => {
    const wrap = wrapRef.current;
    const content = contentRef.current;
    if (!wrap || !content) {
      setOverflows(false);
      return;
    }
    const measure = () => {
      const fontSize = Number.parseFloat(getComputedStyle(wrap).fontSize) || 13;
      setOverflows(content.scrollHeight > fontSize * collapsedEm + 2);
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(content);
    return () => observer.disconnect();
  }, [body.text, collapsedEm]);

  const durationMs = agentInfo ? subagentDurationMs(agentInfo, now) : null;

  return (
    <div className="group/task mb-1 border-l-2 border-border pl-3.5">
      <div className="mb-1 flex min-h-6 items-center gap-2 text-xs text-text-tertiary">
        <span className="font-medium text-muted-foreground">{t("ag.task")}</span>
        {durationMs !== null && (
          <>
            <span aria-hidden="true">·</span>
            <span className="tabular-nums">{formatElapsed(durationMs)}</span>
          </>
        )}
        {(diffTotal.added > 0 || diffTotal.removed > 0) && (
          <>
            <span aria-hidden="true">·</span>
            <DiffStat
              added={diffTotal.added}
              removed={diffTotal.removed}
              className="font-sans text-xs"
            />
          </>
        )}
        {(block.text || block.history) && (
          <div className="ml-auto opacity-0 transition-opacity group-hover/task:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
            <IconButton
              label={t("th.copy")}
              size="xs"
              onClick={() => copyMessage(context.sessionId, [block], t("th.copied"))}
            >
              <CopyIcon />
            </IconButton>
          </div>
        )}
      </div>

      <ImageThumbs
        sessionId={context.sessionId}
        messageId={block.entryId ?? block.id}
        images={body.images}
        imageNumbers={body.imageNumbers}
        pending={body.imagesPending}
        className="mb-2"
      />
      {body.imagesPending > 0 && body.reader.error !== undefined && (
        <HistoryReadStatus {...body.reader} />
      )}
      {block.attachments && block.attachments.length > 0 && (
        <Attachments variant="inline" className="mb-2">
          {block.attachments.map((attachment) => (
            <Attachment
              data={{
                id: attachment.path,
                type: "file",
                url: "",
                filename: attachment.ref ?? attachment.path,
                mediaType: "text/plain",
              }}
              key={attachment.path}
              onClick={() =>
                attachment.kind === "dir"
                  ? revealDir(context.sessionId, attachment.path)
                  : openFile(context.sessionId, { kind: "fs", path: attachment.path })
              }
              title={attachment.path}
            >
              <AttachmentPreview
                fallbackIcon={
                  attachment.kind === "dir" ? (
                    <RefKindIcon kind="dir" className="size-3" />
                  ) : (
                    <FileTypeIcon name={attachment.path} className="size-3" />
                  )
                }
              />
              <AttachmentInfo />
            </Attachment>
          ))}
        </Attachments>
      )}

      {body.text && (
        <div
          ref={wrapRef}
          className={cn(
            "text-ui [--moc-prose-color:var(--muted-foreground)] [--moc-prose-size:var(--font-size-ui)]",
            overflows && !expanded && (context.compact ? "max-h-[4.5em]" : "max-h-[6.75em]"),
            overflows &&
              !expanded &&
              "overflow-hidden [mask-image:linear-gradient(to_bottom,black_55%,transparent)]",
          )}
        >
          <div ref={contentRef}>
            <MessageResponse sessionId={context.sessionId} mode="static">
              {body.text}
            </MessageResponse>
          </div>
        </div>
      )}

      {body.loading && <HistoryReadStatus {...body.reader} />}
      {(overflows || block.textOmitted) && (
        <button
          type="button"
          aria-expanded={expanded}
          onClick={body.toggle}
          className="mt-1.5 text-xs font-medium text-text-tertiary transition-colors hover:text-foreground"
        >
          {expanded ? t("th.collapse") : t("th.expand")}
        </button>
      )}
    </div>
  );
}

const ImageThumbs = memo(function ImageThumbs({
  sessionId,
  messageId,
  images,
  imageNumbers,
  pending = 0,
  className,
}: {
  sessionId: string;
  messageId: string;
  images: ImageSource[];
  imageNumbers?: number[];
  /** 轻量历史里尚未补回的图片；先占位，避免补回后正文被推动。 */
  pending?: number;
  className?: string;
}) {
  const t = useT();
  if (images.length === 0 && pending === 0) return null;
  return (
    <div className={cn("flex flex-wrap gap-2", className)}>
      {images.map((image, index) => {
        const src = imageSrc(image);
        const target = messageImageTarget(sessionId, messageId, index, imageNumbers?.[index]);
        return (
          <ImagePreview
            key={target.origin}
            src={src}
            alt={t("th.image_preview")}
            title={t("th.image_preview")}
            commentTarget={target}
          >
            {(preview) => (
              <button
                type="button"
                onClick={preview}
                className="relative block overflow-hidden rounded-xl bg-card ring-1 ring-inset ring-border-subtle transition-opacity hover:opacity-90"
              >
                <img
                  src={src}
                  alt={t("th.image_attachment")}
                  loading="lazy"
                  decoding="async"
                  className="h-24 max-w-[200px] object-cover"
                />
                {/* 正文用 `#N` 指代这张图（core 按同一顺序给模型编号） */}
                <span className="pointer-events-none absolute bottom-1 left-1 rounded bg-background/85 px-1 text-2xs leading-4 font-medium text-foreground tabular-nums">
                  #{imageNumbers?.[index] ?? index + 1}
                </span>
              </button>
            )}
          </ImagePreview>
        );
      })}
      {Array.from({ length: pending }, (_, index) => (
        <div
          // biome-ignore lint/suspicious/noArrayIndexKey: 占位只按数量渲染
          key={`pending:${index}`}
          role="img"
          aria-label={t("th.image_attachment")}
          className="h-24 w-32 rounded-xl bg-card ring-1 ring-inset ring-border-subtle"
        />
      ))}
    </div>
  );
});

function UserMessage({
  block,
  requireConfirm,
  context,
}: {
  block: Extract<Block, { kind: "user" }>;
  requireConfirm: boolean;
  context: TurnContext;
}) {
  const t = useT();
  const body = useBodyExpansion(block, context.sessionId);
  const { expanded } = body;
  const text =
    block.textOmitted && !body.reader.entry
      ? (planFeedbackTitle(body.text) ?? body.text)
      : body.text;
  const feedback = useMemo(() => parsePlanFeedback(text), [text]);
  const visibleText = feedback?.text ?? text;
  const long =
    Boolean(block.textOmitted) ||
    (feedback && feedback.notes.length > PREVIEW_NOTES) ||
    visibleText.length > CLAMP_CHARS ||
    visibleText.split("\n").length > CLAMP_LINES;
  const editableInput = Boolean(block.entryId) && !block.planExecution && !context.running;
  const canEdit = editableInput && !context.readOnly;
  const canFork =
    editableInput && !context.parentSessionId && context.sessionId !== "draft-session";

  return (
    <div className="group/user flex flex-col items-end gap-1">
      <ImageThumbs
        sessionId={context.sessionId}
        messageId={block.entryId ?? block.id}
        images={body.images}
        imageNumbers={body.imageNumbers}
        pending={body.imagesPending}
        className="justify-end"
      />
      {body.imagesPending > 0 && body.reader.error !== undefined && (
        <HistoryReadStatus {...body.reader} />
      )}
      {block.attachments && block.attachments.length > 0 && (
        <Attachments variant="inline" className="justify-end">
          {block.attachments.map((attachment) => (
            <Attachment
              // FileUIPart 要求 url；路径引用没有可预览 URL，空串让预览落到图标分支。
              data={{
                id: attachment.path,
                type: "file",
                url: "",
                filename: attachment.ref ?? attachment.path,
                mediaType: "text/plain",
              }}
              key={attachment.path}
              onClick={() =>
                attachment.kind === "dir"
                  ? // 目录没有文件页签（read_path 拒绝），改为在文件树里展开定位。
                    revealDir(context.sessionId, attachment.path)
                  : openFile(context.sessionId, { kind: "fs", path: attachment.path })
              }
              title={attachment.path}
            >
              <AttachmentPreview
                fallbackIcon={
                  attachment.kind === "dir" ? (
                    <RefKindIcon kind="dir" className="size-3" />
                  ) : (
                    <FileTypeIcon name={attachment.path} className="size-3" />
                  )
                }
              />
              <AttachmentInfo />
            </Attachment>
          ))}
        </Attachments>
      )}
      {body.text && (
        <div
          data-turn-rail-bubble=""
          className="relative max-w-[92%] rounded-2xl bg-bubble px-3.5 py-2 text-chat text-foreground sm:max-w-[80%]"
        >
          {feedback ? (
            <PlanFeedbackBody
              feedback={feedback}
              messageId={block.id}
              collapsed={long && !expanded}
            />
          ) : (
            <RefText
              className={cn(
                long &&
                  !expanded &&
                  "max-h-[280px] overflow-hidden [mask-image:linear-gradient(to_bottom,black_75%,transparent)]",
              )}
              sessionId={context.sessionId}
              messageId={block.entryId ?? block.id}
              text={text}
              images={body.images}
              imageNumbers={body.imageNumbers}
              attachments={block.attachments ?? []}
            />
          )}
          {body.loading && <HistoryReadStatus {...body.reader} />}
          {long && (
            <button
              type="button"
              aria-expanded={expanded}
              onClick={body.toggle}
              className="mt-1 text-xs font-medium text-muted-foreground hover:text-foreground"
            >
              {expanded ? t("th.collapse") : t("th.expand")}
            </button>
          )}
        </div>
      )}
      {!block.text && block.textOmitted && (
        <div>
          {body.loading && <HistoryReadStatus {...body.reader} />}
          <button
            type="button"
            aria-expanded={body.expanded}
            onClick={body.toggle}
            className="text-xs text-text-tertiary hover:text-foreground"
          >
            {t(body.expanded ? "th.collapse" : "th.expand")}
          </button>
        </div>
      )}
      <div className="flex items-center gap-0.5 opacity-0 transition-opacity group-hover/user:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
        <span className="mr-1 text-2xs tabular-nums text-text-tertiary">
          {clockTime(block.atMs)}
        </span>
        <IconButton
          label={t("th.copy")}
          size="xs"
          onClick={() => copyMessage(context.sessionId, [block], t("th.copied"))}
        >
          <CopyIcon />
        </IconButton>
        {canEdit && block.entryId && (
          <IconButton
            label={t("th.rewind_edit")}
            size="xs"
            onClick={() => {
              const edit = (text: string) =>
                context.onRewind({
                  sessionId: context.sessionId,
                  entryId: block.entryId as string,
                  text,
                  confirm: requireConfirm,
                });
              if (block.history)
                void readBodyText(context.sessionId, block).then(edit).catch(showHistoryError);
              else edit(block.text);
            }}
          >
            <PencilIcon />
          </IconButton>
        )}
        {canFork && block.entryId && (
          <IconButton
            label={t("th.fork_edit")}
            size="xs"
            disabled={context.forking}
            onClick={() =>
              context.onFork({
                sessionId: context.sessionId,
                entryId: block.entryId as string,
              })
            }
          >
            <GitForkIcon />
          </IconButton>
        )}
      </div>
    </div>
  );
}

/** 活跃工作段的动态标题（隔离每秒计时器，避免重渲染折叠主体与已完成工作段）。 */
function LiveWorkTitle({
  sessionId,
  run,
  startedAt,
  changes,
}: {
  sessionId: string;
  run: WorkRun;
  startedAt?: number;
  changes: { added: number; removed: number };
}) {
  const now = useNow(true);
  const focus = useLiveFocus(sessionId, run);
  const origin = run.startMs ?? startedAt;
  const elapsedMs = origin !== undefined ? Math.max(0, now - origin) : undefined;
  return (
    <>
      <span title={focus.text} className="min-w-0 flex-initial overflow-hidden">
        <LiveFocusLabel focus={focus} />
      </span>
      {elapsedMs !== undefined && (
        <span className="shrink-0 text-xs tabular-nums text-text-tertiary">
          {formatDuration(elapsedMs)}
        </span>
      )}
      <PersistentDeadline sessionId={sessionId} />
      {(changes.added > 0 || changes.removed > 0) && (
        <DiffStat {...changes} className="shrink-0 font-sans text-ui opacity-75" />
      )}
    </>
  );
}

function PersistentDeadline({ sessionId }: { sessionId: string }) {
  const deadline = useTranscript((state) => state.bySession[sessionId]?.live?.persistentDeadline);
  const local = useTranscript((state) => state.bySession[sessionId]?.live?.persistentLocal);
  const label = useMemo(() => {
    if (!deadline) return null;
    const date = new Date(deadline);
    return {
      short: date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false }),
      full: date.toLocaleString([], { dateStyle: "medium", timeStyle: "long" }),
    };
  }, [deadline]);
  if (!label) return null;
  return (
    <time dateTime={deadline} title={label.full} className="shrink-0 text-xs text-text-tertiary">
      Persistent until {label.short}
      {local && " · Local"}
    </time>
  );
}

const elementKey = (element: ReactElement) => String(element.key);
const identityElement = (element: ReactElement) => element;
/** 未测量前的行高：长段按内容粗估，减小滚动条跳动和首次测量时的补偿量。 */
function elementEstimate(element: ReactElement): number {
  const props = element.props as {
    blocks?: readonly unknown[];
    children?: unknown;
    block?: { text?: unknown };
  };
  if (element.type === WorkFold) return 32;
  if (element.type === NoticeRow) return 28;
  if (element.type === ActivityGroup) return 28 * Math.max(1, props.blocks?.length ?? 0);
  const text = typeof props.children === "string" ? props.children : props.block?.text;
  // 正文按每行约 80 字符、行高 24px 估算。
  return typeof text === "string" ? 24 * Math.max(1, Math.ceil(text.length / 80)) : 28;
}

/** 活跃段和已完成段共用标题按钮，收尾时原地切换标题和展开状态。 */
function WorkFold({
  id,
  durationMs,
  blocks,
  nested = false,
  active = false,
  defaultOpen,
  autoCollapse = false,
  sessionId,
  run,
  startedAt,
  children,
}: {
  id: string;
  durationMs?: number;
  blocks: readonly Block[];
  nested?: boolean;
  active?: boolean;
  defaultOpen: boolean;
  autoCollapse?: boolean;
  sessionId?: string;
  run?: WorkRun;
  startedAt?: number;
  children: ReactElement[];
}) {
  const t = useT();
  const reducedMotion = useReducedMotion();
  const [pendingAutoCollapse, setPendingAutoCollapse] = useState(
    () => autoCollapse && !reducedMotion,
  );
  // 活跃段与已完成段分开记忆手动选择，自动开合随轮次和偏好变化。
  const [override, setOverride] = useThreadRowState<boolean | "auto">(
    `work:${id}:${active}`,
    "auto",
  );
  const open = override === "auto" ? defaultOpen || pendingAutoCollapse : override;
  const header = useRef<HTMLDivElement>(null);
  const changes = useMemo(() => turnDiffTotal(blocks), [blocks]);

  // 多段工作合并时外层刚挂载，先展示一帧再播放收起动画。
  useEffect(() => {
    if (!pendingAutoCollapse) return;
    const frame = requestAnimationFrame(() => setPendingAutoCollapse(false));
    return () => cancelAnimationFrame(frame);
  }, [pendingAutoCollapse]);

  return (
    <div>
      {/* 展开后滚动时钉在顶端，随时一键收起整段过程，不必滚回开头。 */}
      <div
        ref={header}
        className={cn("sticky bg-background", nested ? "top-7 z-[15] scroll-mt-7" : "top-0 z-20")}
      >
        <button
          type="button"
          onClick={() =>
            toggleKeepingHeader(header.current, open, () =>
              setOverride(open === defaultOpen ? !open : "auto"),
            )
          }
          aria-expanded={open}
          className="group/proc flex h-7 max-w-full items-center gap-1.5 rounded-md text-ui text-muted-foreground transition-colors hover:text-foreground"
        >
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 motion-safe:transition-transform",
              open && "rotate-90",
            )}
          />
          {active && sessionId && run ? (
            <LiveWorkTitle
              sessionId={sessionId}
              run={run}
              startedAt={startedAt}
              changes={changes}
            />
          ) : (
            <>
              <span className="shrink-0">
                {durationMs !== undefined
                  ? t("th.duration", { n: formatDuration(durationMs) })
                  : t("th.process")}
              </span>
              {/* 与「工作了」同字体同字号才共用基线；改动数是附注，降一档不透明度免得压过标题。 */}
              {(changes.added > 0 || changes.removed > 0) && (
                <DiffStat {...changes} className="font-sans text-ui opacity-75" />
              )}
            </>
          )}
        </button>
      </div>
      <FoldPanel
        open={open}
        longList={
          children.length > FOLD_HEIGHT_LIMIT ||
          blocks.length > FOLD_HEIGHT_LIMIT ||
          blocks.some(
            (block) =>
              block.kind === "history-work" ||
              (block.kind === "tool" && childCount(block) > FOLD_HEIGHT_LIMIT),
          )
        }
        className={cn(
          "mt-1 ml-[7px] flex flex-col gap-2 border-l border-border-subtle pl-3",
          nested
            ? "[--moc-row-indent:2.5rem] [--moc-sticky-top:3.5rem]"
            : "[--moc-row-indent:1.25rem] [--moc-sticky-top:1.75rem]",
        )}
      >
        <ThreadWindow
          scope={`work:${id}`}
          items={children}
          rowKey={elementKey}
          estimate={elementEstimate}
          render={identityElement}
          gap={8}
        />
      </FoldPanel>
    </div>
  );
}

/** 尚无活跃工作块或正在流式输出正文时的轻量进行中状态行；计时刷新隔离在内部。 */
function LiveStatusLine({
  sessionId,
  part,
  startedAt,
}: {
  sessionId: string;
  part: TurnPart | undefined;
  startedAt?: number;
}) {
  const now = useNow(true);
  const focus = useLiveFocus(sessionId, part);
  return (
    <div className="flex h-7 max-w-full items-center gap-1.5 text-ui text-muted-foreground">
      <LiveFocusLabel focus={focus} />
      {startedAt !== undefined && (
        <span className="shrink-0 text-xs tabular-nums text-text-tertiary">
          {formatDuration(Math.max(0, now - startedAt))}
        </span>
      )}
      <PersistentDeadline sessionId={sessionId} />
    </div>
  );
}

function AssistantTurn({
  turn,
  last,
  inLatestTurn,
  live,
  liveStartedAt,
  context,
}: {
  turn: Turn;
  last: boolean;
  inLatestTurn: boolean;
  live: boolean;
  liveStartedAt?: number;
  context: TurnContext;
}) {
  const t = useT();
  const workCollapse = usePrefs((state) => state.workCollapse);
  const expandWork = !live && workCollapse === "never";
  const separateWork = workCollapse === "previous" && inLatestTurn;
  const segments = turn.segments;
  const { rows, active, errorNotice, hasProcess } = useMemo(
    () => turnTimeline(turn, live, separateWork),
    [turn, live, separateWork],
  );
  const hasErrorNotice = Boolean(errorNotice);
  // 两个空文本块拼接后也有分隔换行，保持原复制入口的显示条件。
  const hasCopyText = turn.texts.length > 1 || turn.texts.some((block) => block.text.length > 0);
  // 纯文本回复没有外层「Worked」折叠行，在回复尾注补展示本次耗时（与 TUI 对齐）。
  const replyDurationMs = hasProcess
    ? undefined
    : (turn.footer?.durationMs ??
      (turn.footer && turn.user && turn.footer.atMs > turn.user.atMs
        ? turn.footer.atMs - turn.user.atMs
        : undefined));
  const finish = turn.footer?.finishReason;
  const finishText = finishLabel(finish);
  const promptTerminalReason =
    typeof finish === "object" &&
    (finish.Other === "error" || finish.Other === "suspended" || finish.Other === "compacted");
  // 模型未输出任何正文/工具且已收尾：当没有独立错误通知时，显式渲染一条可见提示而非静默留白（本地 Note 不算模型输出）。
  // 提示级终态（error / suspended / compacted）交给 incompleteNotice 呈现具体错误或挂起说明，不误报为「模型未返回任何内容」。
  const emptyReplyNotice =
    !live &&
    !hasErrorNotice &&
    !promptTerminalReason &&
    segments.every((segment) => segment.kind === "note") &&
    turn.texts.length === 0 &&
    Boolean(turn.footer && (finishText || turn.footer.empty));
  const hasModelOrUserTurn =
    Boolean(turn.user) ||
    turn.texts.length > 0 ||
    turn.activity.some((block) => block.kind === "tool" || block.kind === "reasoning");
  const abnormal =
    !live &&
    last &&
    (hasErrorNotice ||
      Boolean(finishText) ||
      Boolean(turn.footer?.empty) ||
      (!turn.footer && hasModelOrUserTurn));
  const commandOnly =
    turn.texts.length === 0 &&
    turn.activity.length > 0 &&
    turn.activity.every((block) => block.kind === "bash");
  const retry =
    abnormal && !commandOnly && !context.readOnly && !context.running
      ? {
          resume: finish === "Cancelled" && !hasErrorNotice,
          run: () => void retrySession(context.sessionId),
        }
      : undefined;
  const forkEntryId = commandOnly ? undefined : assistantTurnForkEntryId(turn);
  const canForkAssistant =
    Boolean(forkEntryId) &&
    !live &&
    !context.running &&
    !context.parentSessionId &&
    context.sessionId !== "draft-session";
  // 非正常收尾时，在各工作段之后常显原因与恢复入口。
  const incompleteNotice =
    !live &&
    !commandOnly &&
    !hasErrorNotice &&
    !emptyReplyNotice &&
    (Boolean(finishText) || (last && !turn.footer && hasModelOrUserTurn));
  const incompleteInfo = incompleteNotice
    ? incompleteNoticeInfo(finish, turn.footer?.failure)
    : undefined;

  const wasLiveRef = useRef(live);
  const justFinished = wasLiveRef.current && !live;
  useEffect(() => {
    wasLiveRef.current = live;
  }, [live]);

  const turnMountedRef = useRef(false);
  useEffect(() => {
    turnMountedRef.current = true;
  }, []);

  const renderSegment = (
    segment: Segment,
    { animateInitial = false, body = false } = {},
  ): ReactElement => {
    switch (segment.kind) {
      case "history-work":
        return (
          <HistoryWorkContent
            key={segment.id}
            sessionId={context.sessionId}
            work={segment.block.work}
            collapsed={body}
            render={(blocks, offset) => {
              const paged = Boolean(segment.block.work.page_starts?.length);
              const parts = historyWorkParts(turn, blocks, offset, paged);
              const items =
                !body && parts.length === 1 && parts[0].kind === "work"
                  ? activityOf(parts[0])
                  : parts.map((part) =>
                      part.kind === "work" ? foldRun(part, !body) : renderSegment(part, { body }),
                    );
              return (
                <ThreadWindow
                  scope={`history:${segment.id}:${offset}`}
                  items={items}
                  rowKey={elementKey}
                  estimate={elementEstimate}
                  render={identityElement}
                  gap={8}
                />
              );
            }}
          />
        );
      case "activity":
        return (
          <ActivityGroup
            key={segment.id}
            blocks={segment.blocks}
            live={live}
            sessionId={context.sessionId}
            animateInitial={animateInitial}
          />
        );
      case "text": {
        const isAnimating = live && segment === segments.at(-1);
        const render = (text: string) => (
          <MessageResponse
            key={segment.id}
            readingId={body ? segment.id : undefined}
            allowWidgets={context.widgets}
            allowSketches={context.sketches}
            sessionId={context.sessionId}
            isAnimating={isAnimating}
            mode={isAnimating ? "streaming" : "static"}
          >
            {text}
          </MessageResponse>
        );
        return segment.block.history ? (
          <HistoricalText
            key={segment.id}
            block={segment.block}
            sessionId={context.sessionId}
            render={render}
          />
        ) : (
          render(segment.block.text)
        );
      }
      case "yield":
        return hasDeferredTool(segment.block) ? (
          <FullHistoryTool
            key={segment.id}
            sessionId={context.sessionId}
            tool={segment.block}
            render={(full) => <YieldCard sessionId={context.sessionId} block={full} />}
          />
        ) : (
          <YieldCard key={segment.id} sessionId={context.sessionId} block={segment.block} />
        );
      case "plan":
        return <PlanCard key={segment.id} sessionId={context.sessionId} block={segment.block} />;
      case "job-notice":
        return (
          <JobNoticeGroup key={segment.id} sessionId={context.sessionId} blocks={segment.blocks} />
        );
      case "compaction":
        return <CompactionDivider key={segment.id} block={segment.block} />;
      case "note":
        return (
          <NoteBlockCard key={segment.id} sessionId={context.sessionId} block={segment.block} />
        );
      case "notice":
        return (
          <NoticeRow
            key={segment.id}
            sessionId={context.sessionId}
            block={segment.block}
            retry={segment === errorNotice ? retry : undefined}
          />
        );
    }
  };

  const activityOf = (run: WorkRun, animateInitial = false): ReactElement[] =>
    run.segments.map((segment) => renderSegment(segment, { animateInitial }));
  const foldRun = (run: WorkRun, nested: boolean): ReactElement => (
    <WorkFold
      key={run.id}
      id={run.id}
      durationMs={run.durationMs}
      blocks={run.blocks}
      nested={nested}
      active={run === active}
      defaultOpen={run === active || expandWork}
      sessionId={context.sessionId}
      run={run}
      startedAt={liveStartedAt}
    >
      {activityOf(run, run === active && turnMountedRef.current)}
    </WorkFold>
  );
  const bodyNodes = rows.map((row): ReactElement => {
    if (row.kind === "group") {
      return (
        <WorkFold
          key={row.id}
          id={row.id}
          defaultOpen={expandWork}
          autoCollapse={justFinished && !expandWork}
          durationMs={row.durationMs}
          blocks={row.blocks}
        >
          {row.inner.map((part) =>
            part.kind === "work" ? foldRun(part, true) : renderSegment(part),
          )}
        </WorkFold>
      );
    }
    return row.kind === "work" ? foldRun(row, false) : renderSegment(row, { body: true });
  });

  return (
    <div className="group/assistant flex flex-col gap-4">
      <ThreadWindow
        scope={`assistant:${turn.id}`}
        items={bodyNodes}
        rowKey={elementKey}
        estimate={elementEstimate}
        render={identityElement}
        gap={16}
      />

      {live && active?.kind !== "work" && (
        <LiveStatusLine sessionId={context.sessionId} part={active} startedAt={liveStartedAt} />
      )}

      {emptyReplyNotice && (
        <NoticeRow
          block={{
            kind: "status",
            id: `${turn.id}:empty`,
            tone: finish === "Cancelled" || finish === "Interrupted" ? "warn" : "error",
            text: finishText
              ? t("th.empty_reply_reason", { reason: finishText })
              : t("th.empty_reply"),
          }}
          retry={retry}
        />
      )}

      {incompleteInfo && (
        <NoticeRow
          block={{
            kind: "status",
            id: `${turn.id}:incomplete`,
            tone: incompleteInfo.tone,
            text: incompleteInfo.text,
          }}
          retry={retry}
        />
      )}

      {last && !context.parentSessionId && <ReviewConclusion sessionId={context.sessionId} />}
      {last && !context.parentSessionId && <SwarmChatEntry sessionId={context.sessionId} />}

      {!live && (hasCopyText || canForkAssistant || turn.footer) && (
        <div className="flex items-center gap-0.5 opacity-0 transition-opacity group-hover/assistant:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
          {hasCopyText && (
            <IconButton
              label={t("th.copy_reply")}
              size="xs"
              onClick={() =>
                copyMessage(
                  context.sessionId,
                  turn.texts,
                  t("th.copied_reply"),
                  turn.activity.find((block) => block.kind === "history-work")?.work,
                )
              }
            >
              <CopyIcon />
            </IconButton>
          )}
          {canForkAssistant && forkEntryId && (
            <IconButton
              label={t("th.fork_from_here")}
              size="xs"
              disabled={context.forking}
              onClick={() =>
                context.onFork({
                  sessionId: context.sessionId,
                  entryId: forkEntryId,
                })
              }
            >
              <GitForkIcon />
            </IconButton>
          )}
          <span className="ml-1.5 flex items-baseline gap-1.5 text-2xs text-text-tertiary">
            {turn.footer?.model && <span>{modelName(turn.footer.model)}</span>}
            {replyDurationMs !== undefined && (
              <span className="tabular-nums">{formatElapsed(replyDurationMs)}</span>
            )}
            {turn.footer && <span className="tabular-nums">{clockTime(turn.footer.atMs)}</span>}
          </span>
        </div>
      )}
    </div>
  );
}

/** 蜂群对话内轻量直达入口：紧贴最新助手回复下方，不占卡片体积。 */
function SwarmChatEntry({ sessionId }: { sessionId: string }) {
  const t = useT();
  const swarm = useTranscript((state) => state.bySession[sessionId]?.swarm);
  if (!swarm || swarm.phase === "off") return null;

  const { phase, paused, pulse } = swarm;
  const working = pulse?.working ?? 0;
  const interrupted = pulse?.interrupted ?? 0;
  const subline =
    phase === "pending"
      ? t("sw.pending")
      : paused
        ? interrupted > 0
          ? `${t("sw.paused")} · ${t("sw.interruptions", { n: interrupted })}`
          : t("sw.paused")
        : interrupted > 0
          ? t("sw.interruptions", { n: interrupted })
          : working > 0
            ? working === 1
              ? t("sw.worker_running")
              : t("sw.workers_running", { n: working })
            : null;

  return (
    <div className="flex flex-col items-start gap-0.5 pt-0.5">
      <button
        type="button"
        onClick={() =>
          usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false })
        }
        className="inline-flex items-center gap-1.5 text-ui font-medium text-brand hover:underline"
      >
        <BeeSprite
          name="coordinator"
          pose={working > 0 && !paused ? "working" : "landed"}
          size="xs"
        />
        <span>{t("sw.open_ui")}</span>
      </button>
      {subline && <span className="text-xs text-text-tertiary">{subline}</span>}
    </div>
  );
}

const RETRY_SECONDS =
  /\d+(?:\.\d+)?(?= 秒后自动重试|s 后重试|s 后发送请求|s · provider |s \((?:attempt )?\d+\/\d+\))/;

/** 默认单行摘要的视觉列宽上限（东亚宽字符按 2 列计，英文按 1 列计），控制首行在 1–2 行内。 */
const NOTICE_SUMMARY_WIDTH = 140;
const RETRY_REASON_WIDTH = 90;

function charDisplayWidth(codePoint: number): number {
  if (
    (codePoint >= 0x1100 && codePoint <= 0x115f) ||
    (codePoint >= 0x2e80 && codePoint <= 0xa4cf) ||
    (codePoint >= 0xac00 && codePoint <= 0xd7a3) ||
    (codePoint >= 0xf900 && codePoint <= 0xfaff) ||
    (codePoint >= 0xfe10 && codePoint <= 0xfe6f) ||
    (codePoint >= 0xff00 && codePoint <= 0xff60) ||
    (codePoint >= 0xffe0 && codePoint <= 0xffe6) ||
    codePoint >= 0x1f300
  ) {
    return 2;
  }
  return 1;
}

function clipNoticeLine(
  line: string,
  maxWidth = NOTICE_SUMMARY_WIDTH,
): { text: string; clipped: boolean } {
  let width = 0;
  let cutIndex = 0;
  let breakIndex = -1;
  let index = 0;
  for (const ch of line) {
    const step = charDisplayWidth(ch.codePointAt(0) ?? 0);
    if (width + step > maxWidth) {
      const target = breakIndex > cutIndex * 0.65 ? breakIndex : cutIndex;
      return { text: `${line.slice(0, target).trimEnd()}…`, clipped: true };
    }
    width += step;
    index += ch.length;
    cutIndex = index;
    if (/[\s,;:，；：·|)]/.test(ch)) {
      breakIndex = index;
    }
  }
  return { text: line, clipped: false };
}

/** 将多行或超长通知拆成默认展示的紧凑摘要与可折叠详情；短单行时 detail 为 undefined。 */
function splitNoticeText(text: string): { summary: string; detail?: string } {
  const trimmed = text.replace(/\r\n?/g, "\n").trim();
  const newline = trimmed.indexOf("\n");
  if (newline < 0) {
    const clipped = clipNoticeLine(trimmed);
    return clipped.clipped ? { summary: clipped.text, detail: trimmed } : { summary: trimmed };
  }
  const firstLine = trimmed.slice(0, newline).trim();
  const rest = trimmed.slice(newline + 1).trim();
  const clipped = clipNoticeLine(firstLine);
  if (clipped.clipped) {
    // 首行本身被截断时，详情保留完整原文（含未截断的首行与后续行），避免展开后仍丢失前半段。
    return { summary: clipped.text, detail: trimmed };
  }
  return rest ? { summary: firstLine, detail: rest } : { summary: firstLine };
}

function NoticeRow({
  sessionId,
  block,
  retry,
}: {
  sessionId?: string;
  block: Extract<Block, { kind: "status" }>;
  retry?: { resume: boolean; run: () => void };
}) {
  const t = useT();
  const [open, setOpen] = useState(false);
  const [dismissing, setDismissing] = useState(false);
  const readOnly = useTranscript((state) =>
    sessionId ? Boolean(state.bySession[sessionId]?.readOnly) : false,
  );
  const now = useNow(Boolean(block.retryWait || block.providerWait?.deadline !== undefined));

  const error = block.tone === "error";
  const parsed = splitNoticeText(block.text);
  let lead = parsed.summary;
  let secondary: string | undefined;
  let detail = parsed.detail;

  if (block.degradation) {
    lead = t("th.degradation_title");
    secondary = block.degradation.summary || undefined;
    const hint = t("th.degradation_hint", { model: block.degradation.model });
    const lines = (block.degradation.evidence ?? []).map((item) => `• ${item}`);
    detail = [hint, ...lines].join("\n");
  } else if (block.retryWait) {
    const { deadline, startedAt, attempt, maxAttempts, reason } = block.retryWait;
    const seconds = (Math.max(0, deadline - Math.max(now, startedAt)) / 1000).toFixed(1);
    if (attempt !== undefined && maxAttempts !== undefined) {
      lead = t("th.retry_attempt", { n: seconds, attempt, max: maxAttempts });
      const rawReason = reason?.replace(/\r\n?/g, "\n").trim();
      if (rawReason) {
        const firstReason = rawReason.split("\n", 1)[0].trim();
        const clipped = clipNoticeLine(firstReason, RETRY_REASON_WIDTH);
        secondary = clipped.text;
        if (!detail && (clipped.clipped || rawReason.includes("\n"))) {
          detail = rawReason;
        }
      }
    } else if (!parsed.summary) {
      lead = t("th.retry_in", { n: seconds });
    } else if (RETRY_SECONDS.test(parsed.summary)) {
      lead = parsed.summary.replace(RETRY_SECONDS, seconds);
    } else {
      lead = t("th.retry_in", { n: seconds });
      secondary = parsed.summary;
    }
  } else if (block.providerWait?.deadline !== undefined) {
    const { deadline, startedAt } = block.providerWait;
    const seconds = (Math.max(0, deadline - Math.max(now, startedAt)) / 1000).toFixed(1);
    if (RETRY_SECONDS.test(parsed.summary)) {
      lead = parsed.summary.replace(RETRY_SECONDS, seconds);
    }
  }

  const canDismiss = Boolean(block.degradation && sessionId && !readOnly);
  const handleDismiss = async () => {
    if (!block.degradation || !sessionId || dismissing) return;
    setDismissing(true);
    try {
      await dismissDegradationNotice(sessionId, block.degradation.wave_id);
    } finally {
      setDismissing(false);
    }
  };

  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-start gap-2 text-ui leading-5">
        {error ? (
          <CircleXIcon className="mt-[3px] size-3.5 shrink-0 text-destructive" />
        ) : (
          <AlertTriangleIcon className="mt-[3px] size-3.5 shrink-0 text-warn" />
        )}
        <div className="min-w-0 flex-1 [overflow-wrap:anywhere]">
          <span
            className={cn(
              error
                ? "text-destructive"
                : block.retryWait || block.providerWait || block.transient
                  ? "tabular-nums text-warn"
                  : "text-muted-foreground",
            )}
          >
            {lead}
          </span>
          {secondary && (
            <span className="text-text-tertiary">
              {" · "}
              {secondary}
            </span>
          )}
        </div>
        {(detail || retry || canDismiss) && (
          <div className="flex shrink-0 items-center gap-2">
            {detail && (
              <button
                type="button"
                aria-expanded={open}
                onClick={() => setOpen((value) => !value)}
                className="inline-flex h-5 items-center gap-0.5 text-xs text-text-tertiary transition-colors hover:text-foreground"
              >
                <span>{t("th.details")}</span>
                <ChevronRightIcon
                  className={cn(
                    "size-3.5 motion-safe:transition-transform duration-180 ease-[var(--ease-out-expo)]",
                    open && "rotate-90",
                  )}
                />
              </button>
            )}
            {canDismiss && (
              <button
                type="button"
                disabled={dismissing}
                onClick={() => void handleDismiss()}
                className="inline-flex h-5 items-center text-xs text-text-tertiary transition-colors hover:text-foreground disabled:opacity-40"
              >
                {t("th.dismiss")}
              </button>
            )}
            {retry && (
              <Button
                size="xs"
                variant={retry.resume ? "success" : "secondary"}
                className="-my-1 h-7 shrink-0 rounded-lg px-2.5 text-xs [&_svg:not([class*='size-'])]:size-3.5"
                onClick={retry.run}
              >
                {retry.resume ? <PlayIcon /> : <RotateCcwIcon />}
                {t(retry.resume ? "cb.resume_work" : "th.retry_short")}
              </Button>
            )}
          </div>
        )}
      </div>
      {detail && (
        <FoldPanel open={open}>
          <div className="group/ndetail relative ml-[22px] rounded-xl bg-code">
            <div className="max-h-72 overflow-y-auto whitespace-pre-wrap [overflow-wrap:anywhere] px-3.5 py-2.5 pr-9 text-xs leading-5 text-muted-foreground">
              {detail}
            </div>
            <div className="absolute top-1.5 right-1.5 opacity-0 transition-opacity group-hover/ndetail:opacity-100 focus-within:opacity-100">
              <CopyButton text={detail} />
            </div>
          </div>
        </FoldPanel>
      )}
    </div>
  );
}

function PlanCard({
  sessionId,
  block,
}: {
  sessionId: string;
  block: Extract<Block, { kind: "plan" }>;
}) {
  const t = useT();
  const plan = useTranscript((state) =>
    state.bySession[sessionId]?.plans.find((item) => item.plan_id === block.planId),
  );
  const review = useTranscript((state) =>
    state.bySession[sessionId]?.planReviews.findLast((item) => item.plan_id === block.planId),
  );
  const reviewing = reviewRunning(review);
  const draftCount = usePlanReview((state) => selectPlanDraftCount(state, sessionId, block.planId));
  const status = PLAN_STATUS_META[plan?.status ?? "draft"];
  const pending = plan?.status === "submitted";
  return (
    <div className="flex items-center gap-3 rounded-xl bg-code px-3.5 py-2.5 ring-1 ring-inset ring-border-subtle">
      <ListChecksIcon
        className={cn("size-4 shrink-0", pending ? "text-brand" : "text-muted-foreground")}
      />
      <div className="min-w-0 flex-1">
        <div className="truncate text-sm font-medium">{plan?.title ?? block.title}</div>
        <div className="flex items-center gap-1.5 text-xs text-text-tertiary">
          <span className="tabular-nums">v{plan?.version ?? block.version}</span>
          <span>·</span>
          <span className={cn("truncate", status.tone)}>{t(status.label)}</span>
          {review && !reviewing && (
            <span className="truncate">
              · {t(`pr.${review.phase}`)}
              {review.round > 0 && ` · ${t("pr.round_n", { n: review.round })}`}
            </span>
          )}
          {pending && draftCount > 0 && (
            <>
              <span>·</span>
              <span className="text-brand">
                {draftCount === 1 ? t("pr.note_one") : t("pr.notes_n", { n: draftCount })}
              </span>
            </>
          )}
        </div>
        {pending && review?.phase === "needs_input" && (
          <p className="mt-1 text-xs text-warn">{t("pr.input_next")}</p>
        )}
        {pending && review?.phase === "failed" && (
          <p className="mt-1 text-xs text-muted-foreground">{t("pr.failure_next")}</p>
        )}
      </div>
      <Button
        size="sm"
        variant={pending ? "default" : "secondary"}
        onClick={() => {
          openFile(sessionId, { kind: "resource", uri: plan?.path ?? block.path }, { pin: true });
        }}
      >
        {pending ? t("planst.review") : t("planst.view")}
        {plan?.status === "approved" && <CheckIcon className="size-3.5 text-success" />}
      </Button>
    </div>
  );
}
