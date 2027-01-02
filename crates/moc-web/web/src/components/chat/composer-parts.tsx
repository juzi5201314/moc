// Composer 的小部件：状态条（任务 / 提示 + 改动、会话速率与状态浮层）、待发队列、会话选项（权限 / 自主程度 / 引擎）、计划开关、上下文圆环、补全菜单。

import {
  CheckCircle2Icon,
  CheckIcon,
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  CircleArrowRightIcon,
  CircleDashedIcon,
  CircleHelpIcon,
  CircleIcon,
  CornerDownLeftIcon,
  GripVerticalIcon,
  ListChecksIcon,
  Loader2Icon,
  PencilIcon,
  RefreshCwIcon,
  ShieldAlertIcon,
  ShieldCheckIcon,
  TerminalIcon,
  XIcon,
} from "lucide-react";
import {
  type CSSProperties,
  type DragEvent,
  memo,
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { FadePresence, FoldPanel, useFrozenValue } from "@/components/common/motion";
import { DiffStat, diffStats } from "@/components/panels/diff-file";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Popover, PopoverAnchor, PopoverContent } from "@/components/ui/popover";
import { Switch } from "@/components/ui/switch";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { AUTONOMY } from "@/lib/autonomy";
import { type MsgKey, useT } from "@/lib/i18n";
import { useMobile } from "@/lib/use-narrow";
import { cn } from "@/lib/utils";
import type { SessionEngine, SessionPermission, TodoItem } from "@/protocol/types";
import type { PendingItem } from "@/store/composer";
import { dismissStartupTip, useConnection } from "@/store/connection";
import {
  setSessionAutonomy,
  setSessionEngine,
  setSessionPermission,
  togglePlanMode,
} from "@/store/lifecycle";
import { usePanel } from "@/store/panel";
import { draftPermission, permissionOptions, usePermissionOptions } from "@/store/permissions";
import { contractKey, useContracts } from "@/store/plan-contract";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { openSettings } from "@/store/ui";
import { OPTION_CHIP } from "./composer-layout";
import { SessionStatusPopover } from "./session-status-popover";

export function ShellModeNotice({
  text,
  permission,
}: {
  text: string;
  permission?: SessionPermission;
}) {
  const t = useT();
  const active = text.startsWith("!");
  const exclude = useFrozenValue(active ? text.startsWith("!!") : null) ?? false;
  return (
    <FoldPanel open={active}>
      <div className="flex flex-wrap items-center gap-1.5 px-4 pt-2.5 text-xs font-medium text-warn">
        <TerminalIcon className="size-3.5 shrink-0" />
        <span>{exclude ? t("cb.bash_exclude") : t("cb.bash_include")}</span>
        {(permission === "workspace" || permission === "workspace_only") && (
          <span>{t("cb.bash_full_access")}</span>
        )}
      </div>
    </FoldPanel>
  );
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

// ---------- 状态条 ----------

/** 状态条右侧的小按钮：只变文字色，点击跳到检查面板对应分页。 */
const STAT =
  "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md px-1.5 transition-colors hover:text-foreground";

/** 提示文案：反引号片段按代码样式渲染。 */
function TipText({ tip }: { tip: string }) {
  return tip.split("`").map((part, index) =>
    index % 2 === 1 ? (
      // leading-none：等宽字体的上下伸部与正文不同，继承行高会撑高行盒，使整行偏离状态条中线。
      // biome-ignore lint/suspicious/noArrayIndexKey: 片段由同一句文案切出，位置即身份
      <code key={index} className="font-mono leading-none text-muted-foreground">
        {part}
      </code>
    ) : (
      part
    ),
  );
}

/**
 * 单行溢出滚屏：放不下时右缘渐隐示意还有后文，悬停后整行匀速平移到末尾，移开复位。
 * 量内层的 offsetWidth：平移走 transform 不改变它，悬停中重测也不会归零。
 */
function ScrollLine({
  title,
  className,
  children,
}: {
  title: string;
  className?: string;
  children: ReactNode;
}) {
  const box = useRef<HTMLSpanElement>(null);
  const line = useRef<HTMLSpanElement>(null);
  const [overflow, setOverflow] = useState(0);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 文案切换时立即重测溢出宽度
  useLayoutEffect(() => {
    const outer = box.current;
    const inner = line.current;
    if (!outer || !inner) return;
    const measure = () =>
      setOverflow(Math.max(0, Math.ceil(inner.offsetWidth - outer.clientWidth)));
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(outer);
    observer.observe(inner);
    return () => observer.disconnect();
  }, [title]);

  // 平移与渐隐没有现成组件，用最少的 Tailwind 组合；速度 50px/s，减弱动效时直接跳到末尾。
  return (
    <span
      ref={box}
      className={cn(
        "group/scroll block min-w-0 overflow-hidden whitespace-nowrap",
        overflow > 0 && "mask-r-from-[calc(100%-1.5rem)] hover:mask-none",
        className,
      )}
      title={title}
    >
      <span
        ref={line}
        className={cn(
          "block w-max",
          overflow > 0 &&
            "transition-transform duration-300 group-hover/scroll:translate-x-(--scroll-shift) group-hover/scroll:delay-300 group-hover/scroll:duration-(--scroll-duration) group-hover/scroll:ease-linear motion-reduce:transition-none",
        )}
        style={
          overflow > 0
            ? ({
                "--scroll-shift": `-${overflow}px`,
                "--scroll-duration": `${overflow * 20}ms`,
              } as CSSProperties)
            : undefined
        }
      >
        {children}
      </span>
    </span>
  );
}

/** 状态条提示：复用单行溢出滚屏展示随机 tip。 */
function TipLine({ tip }: { tip: string }) {
  const t = useT();
  return (
    <ScrollLine
      title={tip.replaceAll("`", "")}
      className="ml-1.5 mr-1 animate-in fade-in-0 duration-300"
    >
      <span className="mr-1 font-medium">{t("cp.tips")}</span>
      <TipText tip={tip} />
    </ScrollLine>
  );
}

function nextTipIndex(current: number, count: number): number {
  return (current + 1 + Math.floor(Math.random() * (count - 1))) % count;
}

/** 进入会话（含新会话）、每次开始运行或手动刷新时随机换一条，且不与上一条重复。 */
function useTip(sessionId: string, running: boolean) {
  const tips = useConnection((state) => state.server?.tips);
  const count = tips?.length ?? 0;
  const [index, setIndex] = useState(() => Math.floor(Math.random() * Math.max(count, 1)));
  const seen = useRef({ sessionId, running });

  const refresh = useCallback(() => {
    if (count > 1) {
      setIndex((current) => nextTipIndex(current, count));
    }
  }, [count]);

  useEffect(() => {
    const previous = seen.current;
    seen.current = { sessionId, running };
    const entered = previous.sessionId !== sessionId;
    const started = running && !previous.running;
    if (count > 1 && (entered || started)) {
      setIndex((current) => nextTipIndex(current, count));
    }
  }, [sessionId, running, count]);

  return {
    tip: tips?.[index % Math.max(count, 1)],
    canRefresh: count > 1,
    refresh,
  };
}

/**
 * 托盘顶部 36px 状态条：左侧有任务时显示任务进度（可展开清单），右侧显示本会话改动；
 * 没有任务但有改动时左侧显示改动汇总；都没有时显示随机提示。
 * 右侧保留 `xx tps` 会话状态入口，用量及 MCP / Skills 收入单浮层。
 */
export const ComposerStatus = memo(function ComposerStatus({
  sessionId,
  todos,
}: {
  sessionId: string;
  todos: TodoItem[];
}) {
  const t = useT();
  const meta = useTranscript((state) => state.metaBySession[sessionId]);
  const running = Boolean(meta?.running);
  const [open, setOpen] = useState(false);
  const { tip, canRefresh, refresh: refreshTip } = useTip(sessionId, running);
  const startupTip = useConnection((state) => state.server?.startup_tip);
  const displayTodos = useFrozenValue(todos.length > 0 ? todos : null) ?? todos;

  const changes = useMemo(() => {
    const paths = new Set<string>();
    let added = 0;
    let removed = 0;
    for (const record of meta?.diffs ?? []) {
      for (const file of record.diff.files) {
        paths.add(file.path);
        const stats = diffStats(file);
        added += stats.added;
        removed += stats.removed;
      }
    }
    return { files: paths.size, added, removed };
  }, [meta?.diffs]);
  const done = todos.filter((item) => item.status === "completed").length;
  const allDone = todos.length > 0 && done === todos.length;
  const inProgress = todos.find((item) => item.status === "in_progress");
  const current = inProgress ?? todos.find((item) => item.status !== "completed");
  const inspect = () =>
    usePanel.getState().openTab(sessionId, { kind: "changes" }, { preview: false });

  // 托盘顶部有 6px 内边距，而状态条下方紧贴白卡；行内容用 6px 底部 padding 上移 3px，
  // 在 42px 可视灰条中垂直居中，同时保持 36px 行高、卡片位置与托盘总高度不变。
  return (
    <div className="@container/status text-ui">
      <div className="flex min-h-9 flex-wrap items-center gap-x-2 gap-y-0.5 px-2.5 pb-1.5 text-muted-foreground sm:h-9 sm:flex-nowrap">
        <div className="flex min-w-0 flex-1 items-center overflow-hidden">
          {todos.length > 0 ? (
            <button
              type="button"
              onClick={() => setOpen((value) => !value)}
              className="flex h-6 min-w-0 max-w-full items-center gap-1.5 overflow-hidden rounded-md px-1.5 text-muted-foreground transition-colors hover:text-foreground"
              aria-expanded={open}
            >
              {inProgress ? (
                <Loader2Icon
                  className={cn("size-3.5 shrink-0 text-brand", running && "animate-spin")}
                />
              ) : allDone ? (
                <CheckCircle2Icon className="size-3.5 shrink-0 text-success" />
              ) : (
                <ListChecksIcon className="size-3.5 shrink-0" />
              )}
              <span
                className={cn(
                  "truncate font-medium text-foreground",
                  changes.files > 0 && "@max-[21em]/status:sr-only",
                )}
              >
                {t("cp.tasks")}
              </span>
              <span className="shrink-0 tabular-nums text-muted-foreground">
                {done}/{todos.length}
              </span>
              {!open && current && (
                <ScrollLine
                  title={current.task}
                  className={cn(
                    "hidden @min-[28rem]/status:block",
                    inProgress && "text-foreground",
                  )}
                >
                  {current.task}
                </ScrollLine>
              )}
              <ChevronDownIcon
                className={cn(
                  "size-3 shrink-0 transition-transform duration-180 ease-[var(--ease-out-expo)]",
                  !open && "rotate-180",
                )}
              />
            </button>
          ) : changes.files > 0 ? (
            <div className="flex min-w-0 items-center gap-2 px-1.5 text-sm leading-5">
              <PencilIcon className="size-4 shrink-0 text-muted-foreground" />
              <span className="truncate text-foreground">
                {t("cp.files_changed", { n: changes.files })}
              </span>
              <DiffStat
                added={changes.added}
                removed={changes.removed}
                className="font-sans text-sm"
              />
            </div>
          ) : startupTip ? (
            <>
              <TipLine tip={startupTip.message} />
              {startupTip.action === "install_git_bash" ? (
                <Button asChild variant="link" size="xs">
                  <a
                    href="https://gitforwindows.org/"
                    target="_blank"
                    rel="noopener noreferrer"
                    onClick={dismissStartupTip}
                  >
                    Git for Windows
                  </a>
                </Button>
              ) : (
                <Button
                  type="button"
                  variant="link"
                  size="xs"
                  onClick={() => {
                    dismissStartupTip();
                    openSettings("tools");
                  }}
                >
                  {t("sb.settings")}
                </Button>
              )}
              <IconButton size="xs" label={t("common.close")} onClick={dismissStartupTip}>
                <XIcon />
              </IconButton>
            </>
          ) : (
            tip && (
              <>
                <TipLine key={tip} tip={tip} />
                {canRefresh && (
                  <Tooltip>
                    <TooltipTrigger asChild>
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-xs"
                        aria-label={t("cp.next_tip")}
                        onClick={refreshTip}
                        className="text-text-tertiary hover:bg-accent hover:text-foreground dark:hover:bg-accent"
                      >
                        <RefreshCwIcon />
                      </Button>
                    </TooltipTrigger>
                    <TooltipContent side="top">{t("cp.next_tip")}</TooltipContent>
                  </Tooltip>
                )}
              </>
            )
          )}
        </div>
        <div className="ml-auto flex shrink-0 items-center gap-1">
          {todos.length > 0 && changes.files > 0 && (
            <button
              type="button"
              onClick={() => inspect()}
              className={STAT}
              title={t("cp.changes")}
            >
              <span>{t("cp.files_n", { n: changes.files })}</span>
              <DiffStat
                added={changes.added}
                removed={changes.removed}
                className="font-sans text-ui @max-[26em]/status:sr-only"
              />
            </button>
          )}
          <SessionStatusPopover sessionId={sessionId} />
        </div>
      </div>
      <FoldPanel open={open && todos.length > 0}>
        <ul className="max-h-48 space-y-0.5 overflow-y-auto px-5 pt-0.5 pb-2 text-ui">
          {displayTodos.map((item, index) => (
            <li
              // biome-ignore lint/suspicious/noArrayIndexKey: todo 由 core 整表替换，位置即身份，任务文本可重复
              key={index}
              className="flex items-start gap-2 py-0.5 leading-5"
            >
              <span className="flex h-5 shrink-0 items-center">
                {item.status === "completed" ? (
                  <CheckCircle2Icon className="size-3.5 text-success" />
                ) : item.status === "in_progress" ? (
                  <Loader2Icon className={cn("size-3.5 text-brand", running && "animate-spin")} />
                ) : (
                  <CircleIcon className="size-3.5 text-text-tertiary" />
                )}
              </span>
              <span
                className={cn(
                  "min-w-0 [overflow-wrap:anywhere]",
                  item.status === "completed"
                    ? "text-text-tertiary line-through"
                    : item.status === "in_progress"
                      ? "font-medium text-foreground"
                      : "text-muted-foreground",
                )}
              >
                {item.task}
              </span>
            </li>
          ))}
        </ul>
      </FoldPanel>
    </div>
  );
});

// ---------- 待发队列 ----------

/** 行首图标区分投递方式：补充当前轮（强调色）、只读提问、普通排队。 */
const PENDING_KIND = {
  steer: { icon: CircleArrowRightIcon, label: "q.steer", className: "text-brand" },
  ask: { icon: CircleHelpIcon, label: "q.ask", className: "" },
  queue: { icon: CircleDashedIcon, label: "q.queue", className: "" },
} as const;

/**
 * 待发区：直接铺在灰托盘上，头部计数 + 折叠，多条排队项支持行内拖动排序；
 * 排队项可编辑回草稿或立即发送（移到队首并中断当前轮），补充项只支持撤回。
 */
export function PendingList({
  items,
  onRemove,
  onEdit,
  onSendNow,
  onMove,
}: {
  items: PendingItem[];
  onRemove: (item: PendingItem) => void;
  onEdit: (item: PendingItem) => void;
  onSendNow?: (item: PendingItem) => void;
  onMove: (key: string, toIndex: number) => void;
}) {
  const t = useT();
  const [collapsed, setCollapsed] = useState(false);
  const [dragKey, setDragKey] = useState<string | null>(null);
  const queueCount = items.reduce((count, item) => count + (item.kind === "queue" ? 1 : 0), 0);

  // 原生 HTML5 拖动：仅对多条排队项启用，拖到目标排队项上/下半区即时重排。
  const onDragOver = (event: DragEvent<HTMLLIElement>, item: PendingItem) => {
    if (!dragKey || dragKey === item.key || item.kind !== "queue") return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "move";
    const from = items.findIndex((entry) => entry.key === dragKey);
    if (from < 0) return;
    let to = items.indexOf(item);
    const rect = event.currentTarget.getBoundingClientRect();
    if (event.clientY > rect.top + rect.height / 2) to += 1;
    if (to > from) to -= 1;
    if (to !== from) onMove(dragKey, to);
  };

  return (
    <>
      <button
        type="button"
        onClick={() => setCollapsed((value) => !value)}
        aria-expanded={!collapsed}
        className="flex h-8 w-full items-center rounded-lg pr-2 pl-4 text-xs text-text-tertiary transition-colors hover:text-foreground"
      >
        <span>{t(items.length === 1 ? "q.count_one" : "q.count_many", { n: items.length })}</span>
        <ChevronDownIcon
          className={cn(
            "ml-auto size-4 transition-transform duration-180 ease-[var(--ease-out-expo)]",
            collapsed && "rotate-180",
          )}
        />
      </button>
      <FoldPanel open={!collapsed}>
        <ul className="max-h-48 space-y-0.5 overflow-y-auto">
          {items.map((item) => {
            const locked = item.locked || (item.kind === "steer" && item.steerId === undefined);
            const queued = item.kind === "queue";
            const canDrag = queued && !item.local && !locked && queueCount > 1;
            const kind =
              PENDING_KIND[item.kind === "steer" ? "steer" : item.mode === "ask" ? "ask" : "queue"];
            return (
              <li
                key={item.key}
                draggable={canDrag}
                onDragStart={
                  canDrag
                    ? (event) => {
                        setDragKey(item.key);
                        event.dataTransfer.setData("text/plain", item.key);
                        event.dataTransfer.effectAllowed = "move";
                      }
                    : undefined
                }
                onDragOver={canDrag ? (event) => onDragOver(event, item) : undefined}
                onDragEnd={canDrag ? () => setDragKey(null) : undefined}
                className={cn(
                  "group flex h-9 min-w-0 items-center gap-3 rounded-lg pr-1.5 pl-4 text-ui text-foreground/75 transition-colors hover:bg-accent hover:text-foreground",
                  dragKey === item.key && "opacity-50",
                )}
              >
                <Tooltip>
                  <TooltipTrigger asChild>
                    <span className="flex size-4 shrink-0 items-center justify-center">
                      <kind.icon
                        className={cn("size-4", kind.className, canDrag && "group-hover:hidden")}
                        role="img"
                        aria-label={t(kind.label)}
                      />
                      {canDrag && (
                        <GripVerticalIcon
                          className="hidden size-4 cursor-grab group-hover:block"
                          aria-hidden="true"
                        />
                      )}
                    </span>
                  </TooltipTrigger>
                  <TooltipContent side="top">
                    {canDrag ? `${t(kind.label)} · ${t("q.drag")}` : t(kind.label)}
                  </TooltipContent>
                </Tooltip>
                <span className="min-w-0 flex-1 truncate">
                  {item.local && (item.local === "unknown" ? t("q.unconfirmed") : t("q.draft"))}
                  {item.text ||
                    item.images.find((image) => image.comment)?.comment?.text ||
                    t("q.image")}
                  {item.images.length > 0 && (
                    <span className="text-text-tertiary">
                      {t("q.images_n", { n: item.images.length })}
                    </span>
                  )}
                </span>
                <span className="flex shrink-0 items-center gap-px opacity-0 transition-opacity focus-within:opacity-100 group-hover:opacity-100 pointer-coarse:opacity-100">
                  {queued && !locked && !item.shell && (
                    <>
                      <IconButton
                        size="xs"
                        side="top"
                        label={t("q.edit")}
                        onClick={() => onEdit(item)}
                      >
                        <PencilIcon className="size-4" />
                      </IconButton>
                      {!item.local && onSendNow && (
                        <IconButton
                          size="xs"
                          side="top"
                          label={t("q.send_now")}
                          onClick={() => onSendNow(item)}
                        >
                          <CornerDownLeftIcon className="size-4" />
                        </IconButton>
                      )}
                    </>
                  )}
                  {/* 移除固定在最右：补充项没有前两个按钮时，同一列不会换成「立即发送」 */}
                  <IconButton
                    size="xs"
                    side="top"
                    label={item.kind === "steer" ? t("q.unsteer") : t("q.dequeue")}
                    disabled={locked}
                    onClick={() => onRemove(item)}
                  >
                    <XIcon className="size-4" />
                  </IconButton>
                </span>
              </li>
            );
          })}
        </ul>
      </FoldPanel>
    </>
  );
}

// ---------- 会话选项：权限 + 自主程度 + 引擎 ----------

const PERMISSIONS: {
  id: Exclude<SessionPermission, "yolo">;
  label: MsgKey;
  description: MsgKey;
  icon: typeof ShieldAlertIcon;
}[] = [
  {
    id: "full",
    label: "perm.full",
    description: "perm.full_desc",
    icon: ShieldAlertIcon,
  },
  {
    id: "workspace",
    label: "perm.workspace",
    description: "perm.workspace_desc",
    icon: ShieldCheckIcon,
  },
];

function AccessRow({
  item,
  checked,
  disabledReason,
  onChange,
}: {
  item: (typeof PERMISSIONS)[number];
  checked: boolean;
  disabledReason?: string;
  onChange: (enabled: boolean) => void;
}) {
  const t = useT();
  const switchId = useId();
  const full = item.id === "full";
  const yolo = full && checked;
  const description =
    disabledReason ??
    t(checked ? (full ? "perm.yolo_desc" : "perm.workspace_only_desc") : item.description);
  return (
    <div className="flex items-start gap-2.5 rounded-lg px-2 py-1.5 focus-within:bg-accent hover:bg-accent">
      <item.icon
        className={cn("mt-0.5 size-4 shrink-0", yolo ? "text-warn" : "text-muted-foreground")}
      />
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2 text-ui">
          {t(item.label)}
          <label
            htmlFor={switchId}
            title={full ? undefined : t("perm.strict")}
            className={cn(
              "ml-auto flex cursor-pointer items-center gap-1.5 text-xs whitespace-nowrap",
              yolo ? "text-warn" : "text-muted-foreground",
            )}
          >
            {t(full ? "perm.yolo" : "perm.strict_short")}
            <DropdownMenuItem
              asChild
              className="cursor-pointer rounded-full p-0.5"
              onSelect={(event) => event.preventDefault()}
            >
              <Switch
                id={switchId}
                role="switch"
                size="sm"
                checked={checked}
                disabled={Boolean(disabledReason)}
                onCheckedChange={onChange}
                aria-label={full ? undefined : t("perm.strict")}
                aria-description={description}
              />
            </DropdownMenuItem>
          </label>
        </div>
        <div className="text-xs leading-4 text-text-tertiary">{description}</div>
      </div>
      <CheckIcon className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
    </div>
  );
}

const ENGINES: { id: SessionEngine; label: MsgKey; description: MsgKey }[] = [
  { id: "standard", label: "engine.standard", description: "engine.standard_desc" },
  { id: "ptc", label: "engine.ptc", description: "engine.ptc_desc" },
  { id: "clm_experimental", label: "engine.clm", description: "engine.clm_desc" },
];

type OptionPage = "cp.autonomy" | "cp.engine";
type OptionNavigation = {
  page: OptionPage | null;
  backRef: RefObject<HTMLDivElement | null>;
  navigate: (event: { preventDefault(): void }, next?: OptionPage) => void;
};
export const SessionOptions = memo(function SessionOptions({
  sessionId,
  disabled,
}: {
  sessionId: string;
  disabled?: boolean;
}) {
  const t = useT();
  const mobile = useMobile();
  const [page, setPage] = useState<OptionPage | null>(null);
  const backRef = useRef<HTMLDivElement>(null);
  const navigate: OptionNavigation["navigate"] = (event, next) => {
    if (!page && !next) return;
    event.preventDefault();
    backRef.current?.focus();
    setPage(next ?? null);
  };
  const drill = mobile || page ? { page, backRef, navigate } : null;
  const info = useTranscript((state) => state.metaBySession[sessionId]?.info);
  const draft = useSessions((state) => state.draftSession);
  const isDraft = sessionId === "draft-session";
  const cwd = isDraft ? draft?.cwd : info?.cwd;
  const entry = usePermissionOptions(sessionId, cwd);
  const options = entry?.options;
  const permission = isDraft
    ? draftPermission(draft, options)
    : (info?.permission ?? options?.current);
  const mode = (id: SessionPermission) => options?.modes.find((option) => option.mode === id);
  const strict = permission === "workspace_only";
  const active = permission && mode(permission);
  const unavailable =
    entry?.error ??
    (options && !active?.available ? (active?.reason ?? t("perm.unavailable")) : undefined);
  const normal = mode("workspace");
  const restricted = mode("workspace_only");
  const workspaceReason =
    !normal?.available && !restricted?.available
      ? (normal?.reason ?? restricted?.reason)
      : undefined;
  const yolo = permission === "yolo";
  const current = active?.available
    ? PERMISSIONS.find((item) => item.id === (yolo ? "full" : strict ? "workspace" : permission))
    : undefined;
  const engine = ENGINES.find((item) => item.id === info?.engine) ?? ENGINES[0];
  const autonomy = AUTONOMY.find((item) => item.id === info?.autonomy) ?? AUTONOMY[0];
  const Icon = current?.icon ?? ShieldAlertIcon;
  const permissionLabel = current
    ? t(yolo ? "perm.yolo" : strict ? "perm.workspace_only" : current.label)
    : t("cp.perm_title");

  const run = (action: Promise<void>) =>
    void action.catch((error) => toast.error(t("sc.switch_failed", { error: errorText(error) })));

  return (
    <DropdownMenu
      onOpenChange={(open) => {
        if (!open) return;
        setPage(null);
        if (!options) void permissionOptions(sessionId, cwd).catch(() => undefined);
      }}
    >
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          disabled={disabled}
          className={cn(OPTION_CHIP, "group/opts max-w-1/3")}
          title={permissionLabel}
          aria-label={yolo ? `${t("cp.options")} · ${t("perm.yolo")}` : t("cp.options")}
        >
          <Icon className={cn("size-3.5 shrink-0", (yolo || unavailable) && "text-warn")} />
          <span className={cn("truncate", (yolo || unavailable) && "text-warn")}>
            {permissionLabel}
            {autonomy.id !== "default" && (
              <span className="text-text-tertiary"> · {t(autonomy.label)}</span>
            )}
            {engine.id !== "standard" && (
              <span className="text-text-tertiary"> · {t(engine.label)}</span>
            )}
          </span>
          <ChevronDownIcon className="size-3 shrink-0 opacity-60 transition-transform duration-150 group-data-[state=open]/opts:rotate-180 @max-lg/composer:hidden" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="start"
        side="top"
        sideOffset={8}
        className="w-72 p-1"
        onEscapeKeyDown={navigate}
        onKeyDown={(event) => {
          if (event.key === "ArrowLeft") navigate(event);
        }}
      >
        {!page && (
          <>
            <DropdownMenuLabel className="px-2 py-1.5 text-2xs font-medium text-text-tertiary">
              {t("cp.perm_title")}
            </DropdownMenuLabel>
            {(unavailable || workspaceReason) && (
              <p className="px-2 py-1 text-xs text-warn">{unavailable ?? workspaceReason}</p>
            )}
            <DropdownMenuGroup>
              {PERMISSIONS.map((item) => {
                const workspace = item.id === "workspace";
                const selected = item.id === current?.id;
                const target =
                  workspace && !normal?.available && restricted?.available
                    ? "workspace_only"
                    : item.id;
                const option = mode(target);
                if (!option?.available && !selected) return null;
                if (selected && (workspace || item.id === "full")) {
                  const next = workspace
                    ? strict
                      ? normal
                      : restricted
                    : mode(yolo ? "full" : "yolo");
                  return (
                    <AccessRow
                      key={item.id}
                      item={item}
                      checked={workspace ? strict : yolo}
                      disabledReason={
                        next?.available ? undefined : (next?.reason ?? t("perm.refresh"))
                      }
                      onChange={(enabled) =>
                        run(
                          setSessionPermission(
                            sessionId,
                            workspace
                              ? enabled
                                ? "workspace_only"
                                : "workspace"
                              : enabled
                                ? "yolo"
                                : "full",
                          ),
                        )
                      }
                    />
                  );
                }
                return (
                  <OptionItem
                    key={item.id}
                    icon={<item.icon className="size-4" />}
                    label={t(item.label)}
                    description={t(
                      target === "workspace_only" ? "perm.workspace_only_desc" : item.description,
                    )}
                    selected={selected}
                    disabled={!option?.available}
                    onSelect={() => run(setSessionPermission(sessionId, target))}
                  />
                );
              })}
            </DropdownMenuGroup>
            <DropdownMenuSeparator />
          </>
        )}
        <OptionGroup drill={drill} title="cp.autonomy" value={t(autonomy.label)}>
          {AUTONOMY.map((item) => (
            <OptionItem
              key={item.id}
              label={t(item.label)}
              description={t(item.description)}
              selected={item.id === autonomy.id}
              onSelect={() => run(setSessionAutonomy(sessionId, item.id))}
            />
          ))}
        </OptionGroup>
        <OptionGroup
          drill={drill}
          title="cp.engine"
          value={
            info?.engine_locked
              ? t("cp.engine_locked", { label: t(engine.label) })
              : t(engine.label)
          }
        >
          {ENGINES.map((item) => (
            <OptionItem
              key={item.id}
              label={t(item.label)}
              description={t(item.description)}
              selected={item.id === engine.id}
              disabled={info?.engine_locked && item.id !== engine.id}
              onSelect={() => run(setSessionEngine(sessionId, item.id))}
            />
          ))}
          {info?.engine_locked && (
            <p className="px-2 pt-1 pb-1.5 text-2xs text-text-tertiary">
              {t("cp.engine_locked_hint")}
            </p>
          )}
        </OptionGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
});

/** 手机上复用同一行作为入口和返回键，切换时不丢失键盘焦点。 */
function OptionGroup({
  drill,
  title,
  value,
  children,
}: {
  drill: OptionNavigation | null;
  title: OptionPage;
  value: string;
  children: ReactNode;
}) {
  const t = useT();
  if (drill?.page && drill.page !== title) return null;
  const label = (
    <>
      <span>{t(title)}</span>
      {!drill?.page && <span className="ml-auto truncate text-xs text-text-tertiary">{value}</span>}
    </>
  );
  if (drill) {
    const { page, backRef, navigate } = drill;
    return (
      <DropdownMenuGroup>
        <DropdownMenuItem
          ref={page ? backRef : undefined}
          className="h-8 rounded-lg px-2 text-ui"
          aria-label={page ? `${t("common.back")} · ${t(title)}` : undefined}
          onSelect={(event) => navigate(event, page ? undefined : title)}
          onKeyDown={(event) => {
            if (!page && event.key === "ArrowRight") navigate(event, title);
          }}
        >
          {page && <ChevronLeftIcon />}
          {label}
          {!page && <ChevronRightIcon className="ml-auto size-3.5" />}
        </DropdownMenuItem>
        {page && children}
      </DropdownMenuGroup>
    );
  }
  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger className="h-8 rounded-lg px-2 text-ui">
        {label}
      </DropdownMenuSubTrigger>
      <DropdownMenuSubContent sideOffset={6} className="w-72 rounded-xl p-1">
        <DropdownMenuGroup>{children}</DropdownMenuGroup>
      </DropdownMenuSubContent>
    </DropdownMenuSub>
  );
}

function OptionItem({
  icon,
  label,
  description,
  selected,
  disabled,
  onSelect,
}: {
  icon?: ReactNode;
  label: string;
  description: string;
  selected: boolean;
  disabled?: boolean;
  onSelect: () => void;
}) {
  return (
    <DropdownMenuItem
      disabled={disabled}
      onSelect={() => !selected && onSelect()}
      className="items-start gap-2.5 rounded-lg px-2 py-1.5"
    >
      {icon && <span className="mt-0.5 text-muted-foreground">{icon}</span>}
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="text-ui text-foreground">{label}</span>
        <span className="text-xs leading-4 text-text-tertiary">{description}</span>
      </span>
      <CheckIcon className={cn("mt-0.5 size-4 text-muted-foreground", !selected && "invisible")} />
    </DropdownMenuItem>
  );
}

// ---------- 计划开关 ----------

/** 只在 plan 模式下出现，点击退出；进入走 `/plan` 或 Alt+J。 */
export const PlanToggle = memo(function PlanToggle({
  sessionId,
  disabled,
}: {
  sessionId: string;
  disabled?: boolean;
}) {
  const t = useT();
  const active = useTranscript((state) =>
    Boolean(state.metaBySession[sessionId]?.info.plan_active),
  );
  const selected = useContracts(
    (s) => s.entries[contractKey(sessionId, "")]?.data.planning_strategy,
  );
  const draftStrategy = useSessions((s) => s.draftSession?.planningStrategy);
  const refresh = () => {
    if (sessionId !== "draft-session")
      void useContracts
        .getState()
        .load(sessionId, "")
        .catch(() => {});
  };
  useEffect(() => {
    if (active && sessionId !== "draft-session")
      void useContracts
        .getState()
        .load(sessionId, "")
        .catch(() => {});
  }, [sessionId, active]);
  const strategy = sessionId === "draft-session" ? draftStrategy : selected;
  return (
    <FadePresence show={active} scale={0.95} duration={0.14} exitDuration={0.12}>
      <Tooltip>
        <TooltipTrigger asChild>
          <button
            type="button"
            disabled={disabled}
            onClick={() =>
              void togglePlanMode(sessionId, false).catch((error) =>
                toast.error(t("slash.plan_failed", { error: errorText(error) })),
              )
            }
            className={cn(OPTION_CHIP, "bg-brand/10 text-brand hover:bg-brand/15 hover:text-brand")}
          >
            <ListChecksIcon className="size-3.5" />
            <span>{t("cp.plan")}</span>
          </button>
        </TooltipTrigger>
        <TooltipContent side="top">{t("cp.plan_exit")} · Alt+J</TooltipContent>
      </Tooltip>
      <DropdownMenu
        onOpenChange={(open) => {
          if (open) refresh();
        }}
      >
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="sm" className="h-6 px-1.5 text-ui" disabled={disabled}>
            {!strategy || strategy === "normal" ? t("pr.normal") : strategy}
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent side="top" align="start">
          {(["normal", "boost", "swarm", "turbo"] as const).map((s) => (
            <DropdownMenuItem
              key={s}
              onSelect={() =>
                void togglePlanMode(sessionId, true, undefined, s)
                  .then(refresh)
                  .catch((error) => toast.error(errorText(error)))
              }
            >
              {s === "normal" ? t("pr.normal") : s[0].toUpperCase() + s.slice(1)}
              {s === (strategy ?? "normal") && <CheckIcon className="ml-auto size-4" />}
            </DropdownMenuItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    </FadePresence>
  );
});

// ---------- 上下文圆环 ----------

// 上下文圆环与 /context 打开同一个总览。
export { ContextRing } from "./status-popovers";

// ---------- 补全菜单 ----------

export type Suggestion = {
  key: string;
  title: string;
  /** `title` 中命中查询的字符下标（码点序号），高亮显示。 */
  titleMatches?: number[];
  /** 标题后的次要信息（如文件所在目录），放不下时从左侧省略。 */
  subtitle?: string;
  subtitleMatches?: number[];
  detail?: string;
  hint?: string;
  /** 详情区首行；缺省为 `title`。 */
  signature?: string;
  /** 来源元信息（如插件名），展示在详情区底部。 */
  source?: string;
  icon?: ReactNode;
};

/** 侧边独立详情卡低于此宽度时，降级为列表远端内嵌详情栏。 */
const SIDE_CARD_MIN_WIDTH = 220;
/** 侧边卡片间距（sideOffset=8）与视口碰撞留白（collisionPadding=12）之和。 */
const SIDE_CHROME_PX = 20;

/** 按码点下标高亮命中字符；无命中时原样返回文本。 */
export function Highlighted({ text, matches }: { text: string; matches?: number[] }) {
  if (!matches?.length) return text;
  const hit = new Set(matches);
  const parts: { text: string; hit: boolean }[] = [];
  Array.from(text).forEach((char, index) => {
    const last = parts.at(-1);
    if (last && last.hit === hit.has(index)) last.text += char;
    else parts.push({ text: char, hit: hit.has(index) });
  });
  return parts.map((part, index) =>
    part.hit ? (
      // biome-ignore lint/suspicious/noArrayIndexKey: 片段按文本顺序生成，不会重排
      <span key={index} className="text-brand">
        {part.text}
      </span>
    ) : (
      part.text
    ),
  );
}

/** 详情卡正文：完整折行展示命令名/路径、参数语法、说明与来源，不截断、不靠隐形占位撑高。 */
function SuggestionDetailBody({ item }: { item: Suggestion }) {
  const showHint = Boolean(item.hint && !item.signature?.includes(item.hint));
  return (
    <div className="space-y-1.5 text-xs">
      <p className="break-all font-mono text-xs font-medium text-foreground">
        {item.signature ?? item.title}
      </p>
      {showHint && (
        <p className="rounded-md bg-[var(--inline-code-bg)] px-2 py-1 font-mono text-2xs leading-relaxed text-muted-foreground [overflow-wrap:anywhere]">
          {item.hint}
        </p>
      )}
      {item.detail && (
        <p className="leading-relaxed break-words text-muted-foreground">{item.detail}</p>
      )}
      {item.source && <p className="text-2xs text-text-tertiary">{item.source}</p>}
    </div>
  );
}

type MenuLayout = {
  placed: boolean;
  actualSide: "top" | "bottom";
  dockSide: boolean;
  /** 外层定位 wrapper 每次变更 transform/尺寸时更新，用于触发侧边浮层同步重定位。 */
  anchorKey: string;
};

/**
 * 观测补全主浮层的真实定位方向与左右剩余空间：
 * - 等外层 Radix Popper 结束 `translate(0, -200%)` 预测量后再挂载侧边浮层，避免首帧闪到屏外；
 * - 任一侧可用宽度 ≥ 220px 时启用侧边独立详情卡，否则降级为远离输入框一端的内嵌栏。
 */
export function useSuggestionLayout(
  menuEl: HTMLDivElement | null,
  preferredSide: "top" | "bottom",
): MenuLayout {
  const [layout, setLayout] = useState<MenuLayout>({
    placed: false,
    actualSide: preferredSide,
    dockSide: true,
    anchorKey: "",
  });

  useLayoutEffect(() => {
    if (!menuEl) return;
    const wrapper = menuEl.closest<HTMLElement>("[data-radix-popper-content-wrapper]");
    const measure = () => {
      const transform = wrapper?.style.transform ?? "";
      // Radix Popper 尚未定位完时会把 wrapper 移到 -200%，此时不读取坐标。
      if (transform.includes("-200%")) return;
      const rect = menuEl.getBoundingClientRect();
      const actualSide: "top" | "bottom" =
        menuEl.dataset.side === "bottom"
          ? "bottom"
          : menuEl.dataset.side === "top"
            ? "top"
            : preferredSide;
      const availableSide = Math.max(window.innerWidth - rect.right, rect.left) - SIDE_CHROME_PX;
      const dockSide = availableSide >= SIDE_CARD_MIN_WIDTH;
      const anchorKey = `${transform}|${Math.round(rect.width)}x${Math.round(rect.height)}|${actualSide}`;
      setLayout((prev) =>
        prev.placed &&
        prev.actualSide === actualSide &&
        prev.dockSide === dockSide &&
        prev.anchorKey === anchorKey
          ? prev
          : { placed: true, actualSide, dockSide, anchorKey },
      );
    };

    measure();
    const resizeObserver = new ResizeObserver(measure);
    resizeObserver.observe(menuEl);
    const mutationObserver = new MutationObserver(measure);
    if (wrapper) {
      mutationObserver.observe(wrapper, { attributes: true, attributeFilter: ["style"] });
    }
    mutationObserver.observe(menuEl, { attributes: true, attributeFilter: ["data-side"] });
    window.addEventListener("resize", measure);
    return () => {
      resizeObserver.disconnect();
      mutationObserver.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [menuEl, preferredSide]);

  return layout;
}

export function SuggestionMenu({
  id,
  side,
  wide = false,
  heading,
  items,
  active,
  onPick,
  onHover,
  inputRef,
}: {
  id: string;
  side: "bottom" | "top";
  /** 路径类候选需要更宽的浮层。 */
  wide?: boolean;
  heading: string;
  items: Suggestion[];
  active: number;
  onPick: (index: number) => void;
  onHover: (index: number) => void;
  /** 输入框容器：在其中点击（移动光标）不算外部交互，不关闭补全。 */
  inputRef: RefObject<HTMLElement | null>;
}) {
  const listRef = useRef<HTMLDivElement>(null);
  const detailRef = useRef<HTMLDivElement>(null);
  const [menuEl, setMenuEl] = useState<HTMLDivElement | null>(null);
  const [titleTruncated, setTitleTruncated] = useState(false);

  const safeActive = Math.min(Math.max(active, 0), Math.max(items.length - 1, 0));
  const current = items[safeActive];
  const { placed, actualSide, dockSide, anchorKey } = useSuggestionLayout(menuEl, side);

  useEffect(() => {
    listRef.current
      ?.querySelector(`[data-index="${safeActive}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [safeActive]);

  // 即使某项既无说明也无参数，若超长标题在行内被截断，仍在详情卡里展示完整文本。
  const currentTitle = current?.title;
  useLayoutEffect(() => {
    if (!anchorKey || !currentTitle) {
      setTitleTruncated(false);
      return;
    }
    const titleEl = listRef.current?.querySelector<HTMLElement>(
      `[data-index="${safeActive}"] [data-slot="suggestion-title"]`,
    );
    setTitleTruncated(Boolean(titleEl && titleEl.scrollWidth > titleEl.clientWidth + 1));
  }, [safeActive, currentTitle, anchorKey]);

  // 依赖 anchorKey：外层列表因过滤缩高/位移时刷新锚对象引用，使侧卡立即跟上。
  const anchorRef = useMemo(
    () =>
      menuEl && anchorKey
        ? {
            current: {
              getBoundingClientRect: () => menuEl.getBoundingClientRect(),
              contextElement: menuEl,
            },
          }
        : undefined,
    [menuEl, anchorKey],
  );

  const hasDetail = Boolean(
    current &&
      (current.detail || current.hint || current.signature || current.source || titleTruncated),
  );
  const showSideDetail = Boolean(placed && dockSide && hasDetail && anchorRef);
  const showInlineDetail = Boolean(placed && !dockSide && hasDetail);
  // 窄屏降级时把详情放在远离输入框的一端（top 置顶、bottom 置底），避免列表位移动摇悬停焦点。
  const inlineDetail = showInlineDetail && current && (
    <div
      ref={detailRef}
      role="note"
      data-slot="suggestion-detail"
      data-placement={actualSide === "top" ? "inline-top" : "inline-bottom"}
      className={cn(
        "max-h-40 shrink-0 overflow-y-auto px-2",
        actualSide === "top"
          ? "mb-1 border-b border-border-subtle pt-1 pb-2"
          : "mt-1 border-t border-border-subtle pt-2 pb-1",
      )}
    >
      <SuggestionDetailBody item={current} />
    </div>
  );

  return (
    <PopoverContent
      ref={setMenuEl}
      side={side}
      align="start"
      sideOffset={4}
      alignOffset={8}
      collisionPadding={12}
      role="presentation"
      onOpenAutoFocus={(event) => event.preventDefault()}
      onCloseAutoFocus={(event) => event.preventDefault()}
      onInteractOutside={(event) => {
        const target = event.target as Node | null;
        if (inputRef.current?.contains(target) || detailRef.current?.contains(target)) {
          event.preventDefault();
        }
      }}
      className={cn(
        "flex max-h-[var(--radix-popover-content-available-height)] max-w-[var(--radix-popover-content-available-width)] flex-col p-1.5",
        wide ? "w-[28rem]" : "w-[22rem]",
      )}
    >
      {actualSide === "top" && inlineDetail}
      <div className="px-2 py-1 text-2xs text-text-tertiary">{heading}</div>
      <div
        ref={listRef}
        id={id}
        className="min-h-0 max-h-64 overflow-y-auto"
        role="listbox"
        aria-label={heading}
      >
        {items.map((item, index) => {
          const hasTrailing = Boolean(item.subtitle || item.hint);
          return (
            <button
              key={item.key}
              type="button"
              role="option"
              id={`${id}-${index}`}
              aria-selected={index === safeActive}
              data-index={index}
              tabIndex={-1}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => onPick(index)}
              onMouseMove={() => onHover(index)}
              className={cn(
                "flex h-[30px] w-full items-center gap-2 rounded-md px-2 text-left text-ui transition-colors",
                index === safeActive ? "bg-accent text-foreground" : "text-popover-foreground",
              )}
            >
              {item.icon && (
                <span className="flex size-4 shrink-0 items-center justify-center text-text-tertiary [&_svg]:size-3.5">
                  {item.icon}
                </span>
              )}
              {/* 有尾随参数/目录时，标题优先不缩并在 72% 处优雅截断，避免挤掉尾随信息或溢出容器；无尾随项时可占满整行。 */}
              <span
                data-slot="suggestion-title"
                className={cn("min-w-0 truncate", hasTrailing && "max-w-[72%] shrink-0")}
              >
                <Highlighted text={item.title} matches={item.titleMatches} />
              </span>
              {item.subtitle && (
                // rtl 让省略号出现在左侧，保留离文件最近的几级目录；bdi 保持路径本身从左到右
                <span dir="rtl" className="min-w-0 truncate text-left text-xs text-text-tertiary">
                  <bdi>
                    <Highlighted text={item.subtitle} matches={item.subtitleMatches} />
                  </bdi>
                </span>
              )}
              {item.hint && (
                <span className="ml-auto min-w-0 truncate font-mono text-2xs text-text-tertiary">
                  {item.hint}
                </span>
              )}
            </button>
          );
        })}
      </div>
      {actualSide === "bottom" && inlineDetail}

      {/* 独立侧边详情卡：与列表几何解耦，主列表高度不随详情跳变；靠输入框一侧与列表齐平。 */}
      <Popover open={showSideDetail}>
        {anchorRef && <PopoverAnchor virtualRef={anchorRef} />}
        {current && (
          <PopoverContent
            ref={detailRef}
            role="note"
            data-slot="suggestion-detail"
            data-placement="side"
            side="right"
            align={actualSide === "top" ? "end" : "start"}
            sideOffset={8}
            collisionPadding={12}
            onOpenAutoFocus={(event) => event.preventDefault()}
            onCloseAutoFocus={(event) => event.preventDefault()}
            onInteractOutside={(event) => event.preventDefault()}
            onEscapeKeyDown={(event) => event.preventDefault()}
            className="max-h-[min(22rem,var(--radix-popover-content-available-height))] w-72 max-w-[var(--radix-popover-content-available-width)] overflow-y-auto p-3"
          >
            <SuggestionDetailBody item={current} />
          </PopoverContent>
        )}
      </Popover>
    </PopoverContent>
  );
}
