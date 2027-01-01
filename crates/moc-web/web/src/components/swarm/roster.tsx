import {
  ArrowUpRightIcon,
  CheckIcon,
  ChevronRightIcon,
  CopyIcon,
  FileTextIcon,
  MoreHorizontalIcon,
  PauseIcon,
  PlayIcon,
  RotateCcwIcon,
  SearchIcon,
  Trash2Icon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { type MsgKey, useT } from "@/lib/i18n";
import { compactTokens, modelName, swarmRoleOptions } from "@/lib/models";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { clearSubagentFocus } from "@/store/ui";
import { BeeTile, memberBeePose } from "./bees";
import { type BoardProps, errorText, isWorker, memberState } from "./data";
import { MemberReasonBlock, OverlapWarningsAlert } from "./overview-parts";
import { CollapsibleProse, cleanPostSnippet, memberTaskTitle } from "./post-body";

export { memberState };

export function MemberStatus({ member }: { member: SwarmMember }) {
  const t = useT();
  const state = memberState(member);
  const variant =
    state === "interrupted" || state === "user"
      ? "warn"
      : state === "working"
        ? "brand"
        : state === "done"
          ? "success"
          : "secondary";
  return <Badge variant={variant}>{t(`sw.${state}`)}</Badge>;
}

function Picker({
  label,
  model,
  roles,
  disabled,
  className,
  onChange,
}: {
  label: string;
  model: string;
  roles?: string[];
  disabled: boolean;
  className?: string;
  onChange: (model: string) => void;
}) {
  const t = useT();
  const specials = [
    { value: "inherit", label: t("sw.inherit"), keywords: ["inherit"] },
    ...(roles ? swarmRoleOptions().filter(({ value }) => roles.includes(value)) : []),
  ];
  return (
    <RoleModelPicker
      ariaLabel={label}
      value={model}
      disabled={disabled}
      displayLabel={specials.find((option) => option.value === model)?.label ?? model}
      muted={model === "inherit"}
      specials={specials}
      className={className}
      onChange={onChange}
    />
  );
}

function isSelectable(m: SwarmMember): boolean {
  return Boolean(m.session_id) && m.status !== "killed" && (Boolean(m.kind) || m.suspended);
}

function isPausable(m: SwarmMember, phase: BoardProps["board"]["summary"]["phase"]): boolean {
  if (!m.kind || !m.session_id || m.status === "killed" || m.suspended || m.status === "stopped") {
    return false;
  }
  return phase === "running";
}

/** 成员详情与治理弹窗：将模型切换、写入范围、完整简报与底层统计收拢于按需弹窗，保持名册行绝对清爽。 */
function MemberDetailDialog({
  board,
  member: m,
  open,
  onOpenChange,
  readOnly,
  paused,
  busy,
  commit,
  jump,
}: BoardProps & {
  member: SwarmMember | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  paused: boolean;
}) {
  const t = useT();
  const cwd = useTranscript((s) => s.bySession[board.summary.root_id]?.info.cwd);
  const [confirmKill, setConfirmKill] = useState(false);
  const [copiedBrief, setCopiedBrief] = useState(false);

  useEffect(() => {
    if (!open) setConfirmKill(false);
  }, [open]);

  if (!m) return null;

  const phase = board.summary.phase;
  const pending = phase === "pending";
  const rowReadOnly = readOnly || paused;
  const editable = !rowReadOnly && m.status !== "killed" && Boolean(m.kind) && phase !== "planning";
  const canPause = !rowReadOnly && isPausable(m, phase);
  const canResume =
    !readOnly &&
    m.status !== "killed" &&
    m.suspended &&
    phase !== "pending" &&
    phase !== "planning" &&
    phase !== "off";
  const root = board.summary.root_id;
  const source = t(`sw.${m.source}` as MsgKey);
  const allChannels = Array.from(new Set(["main", ...m.channels]));

  const enter = () => {
    if (!m.session_id) return;
    onOpenChange(false);
    if (m.kind) navigateToSubagent(root, m.session_id);
    else clearSubagentFocus(root);
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto max-sm:p-4 sm:max-w-xl">
        <DialogHeader>
          <div className="flex items-center gap-3 pr-8">
            <BeeTile name={m.name} pose={memberBeePose(m)} size="sm" />
            <div className="min-w-0 flex-1">
              <DialogTitle className="flex items-center gap-2 text-base">
                <span className="truncate">@{m.name}</span>
                {m.session_id && <MemberStatus member={m} />}
              </DialogTitle>
              <p className="mt-0.5 text-xs text-muted-foreground">
                {t(`sw.${m.kind ?? "coordinator"}`)}
                {m.group && ` · ${m.group}`}
                {m.workspace && ` · ⎇ ${m.workspace}`}
              </p>
            </div>
          </div>
        </DialogHeader>

        <div className="flex flex-col gap-4 text-xs">
          {/* 会话与生命周期操作 */}
          {m.session_id && (
            <div className="flex flex-wrap items-center gap-1.5">
              <Button variant="secondary" size="xs" onClick={enter}>
                <ArrowUpRightIcon data-icon="inline-start" />
                {t(m.kind ? "sw.enter" : "sw.back")}
              </Button>
              {canResume && (
                <Button
                  variant="success"
                  size="xs"
                  disabled={busy}
                  onClick={() =>
                    void commit({ type: "batch", names: [m.name], model: null, resume: true }).then(
                      (ok) => {
                        if (ok) toast.success(t("sw.resuming"));
                      },
                    )
                  }
                >
                  {t("sw.paused_resume")}
                </Button>
              )}
              {canPause && (
                <Button
                  variant="secondary"
                  size="xs"
                  disabled={busy}
                  onClick={() =>
                    void commit({ type: "batch_pause", names: [m.name] }).then((ok) => {
                      if (ok) toast.success(t("sw.batch_paused", { n: 1 }));
                    })
                  }
                >
                  {t("sw.pause")}
                </Button>
              )}
              {editable &&
                !pending &&
                (confirmKill ? (
                  <>
                    <span className="ml-auto text-xs text-warn">{t("sw.confirm_kill")}</span>
                    <Button
                      variant="destructive"
                      size="xs"
                      disabled={busy}
                      onClick={() =>
                        void commit({ type: "kill", name: m.name }).then((ok) => {
                          if (ok) onOpenChange(false);
                        })
                      }
                    >
                      {t("sw.kill")}
                    </Button>
                    <Button variant="ghost" size="xs" onClick={() => setConfirmKill(false)}>
                      {t("sw.cancel")}
                    </Button>
                  </>
                ) : (
                  <Button
                    variant="ghost"
                    size="xs"
                    className="ml-auto text-destructive"
                    onClick={() => setConfirmKill(true)}
                  >
                    {t("sw.kill")}
                  </Button>
                ))}
            </div>
          )}

          {m.reason && m.reason !== "waiting_for_user" && (
            <div className="rounded-lg bg-destructive/10 px-3 py-2">
              <MemberReasonBlock reason={m.reason} cwd={cwd} tone="destructive" defaultOpen />
            </div>
          )}

          {/* 模型配置 */}
          <div className="flex flex-col gap-1.5">
            <span className="text-2xs font-medium text-text-tertiary">
              {t("sw.model_title")} · {source}
            </span>
            {editable ? (
              <Picker
                label={`${t("sw.model")} · ${m.name}`}
                disabled={busy}
                model={m.next_model ?? m.model}
                onChange={(model) => void commit({ type: "model", name: m.name, model })}
              />
            ) : (
              <span className="font-mono text-xs text-foreground break-all">{m.model}</span>
            )}
            {m.next_model && (
              <p className="text-xs text-muted-foreground break-all">
                {m.model} → {t("sw.next")} {m.next_model}
              </p>
            )}
          </div>

          {m.kind && (
            <div className="flex flex-col gap-2.5">
              <div className="flex flex-col gap-1">
                <span className="text-2xs font-medium text-text-tertiary">{t("sw.writes")}</span>
                {m.writes.length > 0 ? (
                  <div className="flex flex-wrap items-center gap-1">
                    {m.writes.map((path) => (
                      <code
                        key={path}
                        className="rounded-md bg-accent px-1.5 py-0.5 font-mono text-2xs text-foreground break-all"
                      >
                        {path}
                      </code>
                    ))}
                  </div>
                ) : (
                  <span className="text-muted-foreground">{t("sw.read_only_scope")}</span>
                )}
              </div>

              {(m.dependencies || m.acceptance || m.recruiter || allChannels.length > 0) && (
                <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1.5">
                  {m.dependencies && (
                    <div className="contents">
                      <dt className="text-text-tertiary">{t("sw.dependencies")}</dt>
                      <dd className="min-w-0 text-foreground [overflow-wrap:anywhere]">
                        {m.dependencies}
                      </dd>
                    </div>
                  )}
                  {m.acceptance && (
                    <div className="contents">
                      <dt className="text-text-tertiary">{t("sw.acceptance")}</dt>
                      <dd className="min-w-0 text-foreground [overflow-wrap:anywhere]">
                        {m.acceptance}
                      </dd>
                    </div>
                  )}
                  {m.recruiter && (
                    <div className="contents">
                      <dt className="text-text-tertiary">{t("sw.recruiter")}</dt>
                      <dd className="text-foreground">@{m.recruiter}</dd>
                    </div>
                  )}
                  <div className="contents">
                    <dt className="text-text-tertiary">{t("sw.channels")}</dt>
                    <dd className="font-mono text-2xs text-foreground">
                      {allChannels.map((c) => `#${c}`).join(" ")}
                    </dd>
                  </div>
                </dl>
              )}
            </div>
          )}

          {m.brief && (
            <div className="flex flex-col gap-1.5 rounded-xl bg-code px-3 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="text-2xs font-medium text-text-tertiary">{t("sw.brief")}</span>
                <IconButton
                  size="xs"
                  label={t(copiedBrief ? "sw.copied" : "sw.copy")}
                  onClick={() =>
                    void navigator.clipboard
                      .writeText(m.brief)
                      .then(() => {
                        setCopiedBrief(true);
                        toast.success(t("sw.copied"));
                        window.setTimeout(() => setCopiedBrief(false), 1400);
                      })
                      .catch((err) => toast.error(errorText(err)))
                  }
                >
                  {copiedBrief ? <CheckIcon className="text-success" /> : <CopyIcon />}
                </IconButton>
              </div>
              <CollapsibleProse
                text={m.brief}
                jump={jump}
                maxHeightClass="max-h-48"
                maxLines={10}
                charBudget={600}
                className="text-xs leading-relaxed text-foreground"
              />
            </div>
          )}

          {m.session_id && (
            <div className="flex flex-wrap gap-x-3 gap-y-1 border-t border-border-subtle pt-2.5 font-mono text-2xs tabular-nums text-text-tertiary">
              <span>
                {m.steps} {t("sw.steps")}
              </span>
              <span>
                {m.posts} {t("sw.posts")}
              </span>
              <span>
                {t("sw.unread")} {m.unread}
              </span>
              <span title={`${m.tokens.toLocaleString()} tokens`}>
                {compactTokens(m.tokens) || "0"} tokens
              </span>
              <span>
                {t("sw.through")} #{m.processed}
              </span>
              <span>
                {t("sw.wait_cursor")} #{m.waiting_since}
              </span>
              <span>{t(m.mentions_only ? "sw.mentions" : "sw.visible")}</span>
            </div>
          )}
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** 运行态极简名册行（对齐 Antigravity Members）：无外框、无彩色徽标、默认无多选框，点击直达成员会话。 */
function CleanMemberRow({
  board,
  member: m,
  readOnly,
  paused,
  busy,
  commit,
  managing,
  selectable,
  checked,
  onCheck,
  onOpenDetails,
}: BoardProps & {
  paused: boolean;
  member: SwarmMember;
  managing: boolean;
  selectable: boolean;
  checked: boolean;
  onCheck: (next: boolean) => void;
  onOpenDetails: () => void;
}) {
  const t = useT();
  const cwd = useTranscript((s) => s.bySession[board.summary.root_id]?.info.cwd);
  const phase = board.summary.phase;
  const rowReadOnly = readOnly || paused;
  const editable = !rowReadOnly && m.status !== "killed" && Boolean(m.kind) && phase !== "planning";
  const canPause = !rowReadOnly && isPausable(m, phase);
  const canResume =
    !readOnly &&
    m.status !== "killed" &&
    m.suspended &&
    phase !== "pending" &&
    phase !== "planning" &&
    phase !== "off";
  const root = board.summary.root_id;
  const isCoord = !m.kind;
  const st = memberState(m);
  const isWorking = st === "working";
  const isWarn = st === "interrupted" || st === "user" || st === "stopped";
  const isRetired = st === "killed";
  const taskTitle = memberTaskTitle(m, 96);

  const extraChannels = Array.from(new Set(m.channels)).filter((c) => c && c !== "main");
  const shortModel = modelName(m.model);
  const seqLabel = m.last_post?.seq
    ? `#${m.last_post.seq}`
    : m.posts > 0
      ? `${m.posts} ${t("sw.posts")}`
      : "";

  const openSession = () => {
    if (!m.session_id) return;
    if (m.kind) navigateToSubagent(root, m.session_id);
    else clearSubagentFocus(root);
  };

  const handleRowClick = (e: React.MouseEvent<HTMLElement>) => {
    const target = e.target as HTMLElement;
    if (target.closest("button, a, [role='checkbox'], [role='menuitem']")) return;
    if (managing && selectable) {
      onCheck(!checked);
      return;
    }
    if (m.session_id) openSession();
    else onOpenDetails();
  };

  // 主状态文案：协调者显示 Coordinator；Working/Interrupted 用极轻纯色字；待命直接把短任务名放到第一行。
  const inlineStatus = isCoord ? (
    <span
      className={cn(
        "truncate text-xs",
        isWorking ? "font-medium text-brand" : "text-muted-foreground",
      )}
    >
      {isWorking ? `${t("sw.coordinator")} · ${t("sw.working")}` : t("sw.coordinator")}
    </span>
  ) : isWarn ? (
    <span className="truncate text-xs font-medium text-warn">{t(`sw.${st}`)}</span>
  ) : isWorking ? (
    <span className="truncate text-xs font-medium text-brand">{t("sw.working")}</span>
  ) : taskTitle ? (
    <span className="min-w-0 truncate text-xs text-muted-foreground">{taskTitle}</span>
  ) : isRetired ? (
    <span className="truncate text-xs text-text-tertiary">{t("sw.removed")}</span>
  ) : null;

  const showSecondTaskLine = !isCoord && !isRetired && (isWorking || isWarn) && Boolean(taskTitle);

  const liveLine = (() => {
    if (isWorking && m.activity) {
      return (
        <p className="mt-1 truncate text-xs" title={m.activity}>
          <Shimmer as="span">{m.activity}</Shimmer>
        </p>
      );
    }
    if (m.reason && m.reason !== "waiting_for_user") {
      return (
        <div className="mt-1">
          <MemberReasonBlock reason={m.reason} cwd={cwd} tone={isWarn ? "warn" : "destructive"} />
        </div>
      );
    }
    if (m.last_post?.text) {
      const preview = cleanPostSnippet(m.last_post.text, isCoord ? 220 : 180);
      if (preview) {
        return (
          <p
            title={preview}
            className={cn(
              "mt-1 text-xs leading-relaxed text-muted-foreground",
              isCoord ? "line-clamp-2" : "truncate",
            )}
          >
            {preview}
          </p>
        );
      }
    }
    if (!isCoord && !isRetired) {
      return <p className="mt-1 text-xs text-text-tertiary">{t("sw.no_posts")}</p>;
    }
    return null;
  })();

  const statusDot =
    isRetired || board.summary.phase === "off"
      ? null
      : isWarn
        ? "warn"
        : isWorking
          ? "working"
          : null;

  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: 键盘聚焦操作由姓名按钮与菜单按钮承载
    <article
      onClick={handleRowClick}
      className={cn(
        "group/mrow relative flex items-start gap-2.5 rounded-xl px-2.5 py-2.5 transition-colors [overflow-wrap:anywhere]",
        checked ? "bg-accent/70" : "hover:bg-surface-hover",
        (m.session_id || (managing && selectable)) && "cursor-pointer",
        isRetired && "opacity-65",
      )}
    >
      {managing && selectable && (
        <Checkbox
          aria-label={`@${m.name}`}
          checked={checked}
          disabled={busy}
          className="mt-3.5 shrink-0"
          onCheckedChange={(val) => onCheck(val === true)}
        />
      )}

      <BeeTile name={m.name} pose={memberBeePose(m)} size="md" statusDot={statusDot} />

      <div className="min-w-0 flex-1">
        <header className="flex min-h-[22px] items-center gap-2">
          <div className="flex min-w-0 flex-1 items-baseline gap-2">
            <button
              type="button"
              onClick={() => (m.session_id ? openSession() : onOpenDetails())}
              className="shrink-0 text-ui font-semibold text-foreground hover:underline"
            >
              @{m.name}
            </button>
            {inlineStatus}
          </div>

          <div className="relative flex max-w-[45%] min-w-0 shrink items-center justify-end">
            {(shortModel || seqLabel) && (
              <span
                title={m.model}
                className="flex min-w-0 items-center gap-1 font-mono text-2xs tabular-nums text-text-tertiary transition-opacity group-hover/mrow:opacity-0 group-focus-within/mrow:opacity-0 pointer-coarse:pr-7"
              >
                {shortModel && <span className="max-w-[9rem] min-w-0 truncate">{shortModel}</span>}
                {shortModel && seqLabel && <span className="shrink-0">·</span>}
                {seqLabel && <span className="shrink-0">{seqLabel}</span>}
              </span>
            )}
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <IconButton
                  size="xs"
                  label={`${t("sw.member_actions")} · @${m.name}`}
                  className="absolute right-0 opacity-0 transition-opacity group-hover/mrow:opacity-100 focus-visible:opacity-100 data-[state=open]:opacity-100 pointer-coarse:opacity-100"
                >
                  <MoreHorizontalIcon />
                </IconButton>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="w-44">
                {m.session_id && (
                  <DropdownMenuItem onSelect={openSession}>
                    <ArrowUpRightIcon />
                    <span>{t(m.kind ? "sw.enter" : "sw.back")}</span>
                  </DropdownMenuItem>
                )}
                <DropdownMenuItem onSelect={onOpenDetails}>
                  <FileTextIcon />
                  <span>{t("sw.member_details")}</span>
                </DropdownMenuItem>
                {(canResume || canPause) && <DropdownMenuSeparator />}
                {canResume && (
                  <DropdownMenuItem
                    disabled={busy}
                    onSelect={() =>
                      void commit({
                        type: "batch",
                        names: [m.name],
                        model: null,
                        resume: true,
                      }).then((ok) => {
                        if (ok) toast.success(t("sw.resuming"));
                      })
                    }
                  >
                    <PlayIcon />
                    <span>{t("sw.paused_resume")}</span>
                  </DropdownMenuItem>
                )}
                {canPause && (
                  <DropdownMenuItem
                    disabled={busy}
                    onSelect={() =>
                      void commit({ type: "batch_pause", names: [m.name] }).then((ok) => {
                        if (ok) toast.success(t("sw.batch_paused", { n: 1 }));
                      })
                    }
                  >
                    <PauseIcon />
                    <span>{t("sw.pause")}</span>
                  </DropdownMenuItem>
                )}
                {editable && (
                  <>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem variant="destructive" onSelect={onOpenDetails}>
                      <Trash2Icon />
                      <span>{t("sw.kill")}</span>
                    </DropdownMenuItem>
                  </>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
        </header>

        {showSecondTaskLine && (
          <p className="mt-0.5 truncate text-xs text-muted-foreground" title={taskTitle}>
            {taskTitle}
          </p>
        )}

        {extraChannels.length > 0 && (
          <div className="mt-1 flex flex-wrap items-center gap-1">
            <span className="inline-flex h-[18px] items-center rounded-full bg-accent px-2 font-mono text-2xs text-muted-foreground">
              {extraChannels.map((c) => `#${c}`).join(" ")}
            </span>
          </div>
        )}

        {liveLine}

        {m.proposed_model && editable && (
          <div className="mt-2 flex flex-wrap items-center gap-2 rounded-lg bg-warn/[0.08] px-2.5 py-1.5 text-xs">
            <span className="font-mono text-xs text-foreground break-all">
              {t("sw.proposal")}: {m.proposed_model}
            </span>
            <div className="ml-auto flex items-center gap-1">
              <Button
                size="xs"
                variant="secondary"
                disabled={busy}
                onClick={() => void commit({ type: "decide_model", name: m.name, accept: true })}
              >
                {t("sw.yes")}
              </Button>
              <Button
                size="xs"
                variant="ghost"
                disabled={busy}
                onClick={() => void commit({ type: "decide_model", name: m.name, accept: false })}
              >
                {t("sw.no")}
              </Button>
            </div>
          </div>
        )}
      </div>
    </article>
  );
}

/** 待审草案专用行：仅在 pending 审批阶段展示，便于逐项核对模型、写入范围、简报与验收条件。 */
function PendingDraftCard({
  member: m,
  readOnly,
  busy,
  commit,
  jump,
}: Pick<BoardProps, "readOnly" | "busy" | "commit" | "jump"> & {
  member: SwarmMember;
}) {
  const t = useT();
  const editable = !readOnly && Boolean(m.kind);
  const title = memberTaskTitle(m, 96);

  return (
    <article className="flex flex-col gap-3 rounded-xl bg-code p-3.5">
      <div className="flex items-start gap-3">
        <BeeTile name={m.name} pose="landed" size="sm" />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-baseline gap-2">
            <strong className="text-ui font-semibold text-foreground">@{m.name}</strong>
            <span className="text-xs text-muted-foreground">
              {t(`sw.${m.kind ?? "coordinator"}`)}
              {m.group && ` · ${m.group}`}
              {m.workspace && ` · ⎇ ${m.workspace}`}
            </span>
          </div>
          {title && <p className="mt-0.5 text-xs text-muted-foreground">{title}</p>}
        </div>
      </div>

      <div className="flex flex-col gap-1">
        <span className="text-2xs font-medium text-text-tertiary">{t("sw.model_title")}</span>
        {editable ? (
          <Picker
            label={`${t("sw.model")} · ${m.name}`}
            disabled={busy}
            model={m.next_model ?? m.model}
            onChange={(model) => void commit({ type: "model", name: m.name, model })}
          />
        ) : (
          <span className="font-mono text-xs text-foreground break-all">{m.model}</span>
        )}
      </div>

      {m.kind && (
        <div className="flex flex-col gap-1.5 text-xs">
          <div className="flex flex-wrap items-center gap-1">
            <span className="mr-1 text-2xs font-medium text-text-tertiary">{t("sw.writes")}</span>
            {m.writes.length > 0 ? (
              m.writes.map((path) => (
                <code
                  key={path}
                  className="rounded-md bg-accent px-1.5 py-0.5 font-mono text-2xs text-foreground break-all"
                >
                  {path}
                </code>
              ))
            ) : (
              <span className="text-muted-foreground">{t("sw.read_only_scope")}</span>
            )}
          </div>
          {m.dependencies && (
            <div className="flex flex-wrap items-baseline gap-x-2">
              <span className="text-2xs font-medium text-text-tertiary">
                {t("sw.dependencies")}
              </span>
              <span className="text-foreground [overflow-wrap:anywhere]">{m.dependencies}</span>
            </div>
          )}
          {m.acceptance && (
            <div className="flex flex-wrap items-baseline gap-x-2">
              <span className="text-2xs font-medium text-text-tertiary">{t("sw.acceptance")}</span>
              <span className="text-foreground [overflow-wrap:anywhere]">{m.acceptance}</span>
            </div>
          )}
        </div>
      )}

      {m.brief && (
        <div className="rounded-lg bg-background/75 px-3 py-2">
          <CollapsibleProse
            text={m.brief}
            jump={jump}
            maxHeightClass="max-h-24"
            maxLines={4}
            charBudget={240}
            className="text-xs leading-relaxed text-foreground"
          />
        </div>
      )}
    </article>
  );
}

export function Roster(props: BoardProps & { paused?: boolean; selectSignal?: number }) {
  const { board, busy, commit, readOnly, selectSignal = 0 } = props;
  const paused = props.paused ?? board.summary.paused;
  const rowReadOnly = readOnly || paused;
  const t = useT();
  const pending = board.summary.phase === "pending";
  const [query, setQuery] = useState("");
  const [showRemoved, setShowRemoved] = useState(false);
  const [mode, setMode] = useState<"revise" | "cancel" | null>(null);
  const [feedback, setFeedback] = useState("");
  const [managing, setManaging] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [selectionVersion, setSelectionVersion] = useState<number | null>(null);
  const [batchModel, setBatchModel] = useState("");
  const [confirmBatchKill, setConfirmBatchKill] = useState(false);
  const [detailMemberName, setDetailMemberName] = useState<string | null>(null);
  const lastSignal = useRef(0);

  const workers = board.members.filter(isWorker);
  const kinds = useMemo(
    () => Array.from(new Set(workers.flatMap((m) => (m.kind ? [m.kind] : [])))),
    [workers],
  );

  const q = query.trim().toLowerCase();
  const matches = (m: SwarmMember) =>
    !q ||
    `${m.name} ${m.kind ?? "coordinator"} ${m.group} ${m.model} ${m.task_title ?? ""} ${m.brief} ${m.activity ?? ""} ${m.last_post?.text ?? ""} ${m.writes.join(" ")}`
      .toLowerCase()
      .includes(q);

  const coordinator = board.members.find((m) => !m.kind);
  const nonCoordinator = board.members.filter((m) => Boolean(m.kind));
  const liveOthers = nonCoordinator.filter((m) => m.status !== "killed" && matches(m));
  const retired = nonCoordinator.filter((m) => m.status === "killed" && matches(m));

  const selectableMembers = board.members.filter(isSelectable);
  const selectableBees = selectableMembers.filter((m) => Boolean(m.kind));
  const visibleBees = liveOthers.filter(isSelectable);
  const interrupted = selectableMembers.filter((m) => m.suspended);
  const canBatch =
    !readOnly &&
    !pending &&
    board.summary.phase !== "planning" &&
    board.summary.phase !== "off" &&
    (paused || selectableMembers.length > 0);

  // 点击顶部或 Overview 的 Recover / Resume swarm 时，自动开启批量管理并预选中所有中断成员。
  useEffect(() => {
    if (!selectSignal || selectSignal === lastSignal.current) return;
    lastSignal.current = selectSignal;
    const next = board.members.filter((m) => isSelectable(m) && m.suspended);
    setManaging(true);
    setSelected(new Set(next.map((m) => m.name)));
    setSelectionVersion(next.length > 0 ? board.summary.version : null);
    setBatchModel("");
    setConfirmBatchKill(false);
  }, [selectSignal, board.members, board.summary.version]);

  const targets = selectableMembers.filter((m) => selected.has(m.name));
  const retry = targets.filter((m) => m.suspended);
  const pausable = targets.filter((m) => isPausable(m, board.summary.phase));
  const coordinatorSelected = targets.some((m) => !m.kind);
  const rearm = paused && interrupted.length === 0;
  const stale =
    selected.size > 0 &&
    selectionVersion !== null &&
    (board.summary.version !== selectionVersion || targets.length !== selected.size);

  const updateSelection = (next: Set<string>) => {
    setSelected(next);
    setConfirmBatchKill(false);
    setSelectionVersion(next.size > 0 ? board.summary.version : null);
    if (next.size === 0) setBatchModel("");
  };

  const resetBatch = () => {
    setSelected(new Set());
    setSelectionVersion(null);
    setBatchModel("");
    setConfirmBatchKill(false);
  };

  const exitManage = () => {
    setManaging(false);
    resetBatch();
  };

  const toggleCheck = (name: string, nextChecked: boolean) => {
    const next = new Set(selected);
    if (nextChecked) next.add(name);
    else next.delete(name);
    updateSelection(next);
  };

  const runBatchModel = async (resume: boolean) => {
    const chosen = batchModel ? targets : retry;
    const ok = await commit({
      type: "batch",
      names: chosen.map((m) => m.name),
      model: batchModel || null,
      resume,
    });
    if (ok) {
      toast.success(t(resume ? "sw.resuming" : "sw.staged"));
      exitManage();
    }
  };

  const runBatchPause = async () => {
    const ok = await commit({
      type: "batch_pause",
      names: pausable.map((m) => m.name),
    });
    if (ok) {
      toast.success(t("sw.batch_paused", { n: pausable.length }));
      exitManage();
    }
  };

  const runBatchKill = async () => {
    const ok = await commit({
      type: "batch_kill",
      names: targets.map((m) => m.name),
    });
    if (ok) {
      toast.success(t("sw.batch_killed", { n: targets.length }));
      exitManage();
    }
  };

  const isActiveMember = (m: SwarmMember) => {
    const st = memberState(m);
    return st === "working" || st === "interrupted" || st === "user" || st === "queued";
  };
  const activeMembers = liveOthers.filter(isActiveMember);
  const standbyMembers = liveOthers.filter((m) => !isActiveMember(m));
  const detailMember = detailMemberName
    ? (board.members.find((m) => m.name === detailMemberName) ?? null)
    : null;

  const renderSection = (label: string, list: SwarmMember[]) => {
    if (!list.length) return null;
    return (
      <section className="flex flex-col gap-0.5">
        <div className="flex items-center gap-1.5 px-2.5 pb-1">
          <h3 className="text-2xs font-medium text-text-tertiary">{label}</h3>
          <span className="font-mono text-2xs tabular-nums text-text-tertiary/80">
            {list.length}
          </span>
        </div>
        <div className="flex flex-col">
          {list.map((m) => (
            <CleanMemberRow
              key={m.name}
              {...props}
              readOnly={readOnly}
              paused={paused}
              member={m}
              managing={managing}
              selectable={canBatch && isSelectable(m)}
              checked={selected.has(m.name)}
              onCheck={(next) => toggleCheck(m.name, next)}
              onOpenDetails={() => setDetailMemberName(m.name)}
            />
          ))}
        </div>
      </section>
    );
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3.5">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-3.5">
          {/* 顶部单行搜索栏 + 按需批量管理开关 */}
          <div className="flex items-center gap-2">
            <div className="relative flex min-w-0 flex-1 items-center">
              <SearchIcon className="pointer-events-none absolute left-2.5 size-3.5 text-text-tertiary" />
              <Input
                type="search"
                className="h-8 w-full pl-8 text-ui"
                aria-label={t("sw.search_members")}
                placeholder={t("sw.search_members")}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </div>
            {canBatch && (selectableBees.length > 0 || interrupted.length > 0) && (
              <Button
                size="xs"
                variant={managing ? "secondary" : "ghost"}
                onClick={() => (managing ? exitManage() : setManaging(true))}
              >
                {t(managing ? "sw.manage_done" : "sw.manage")}
              </Button>
            )}
          </div>

          {/* 仅在主动开启 Manage 或触发 Recover 时显现快捷多选条 */}
          {canBatch && managing && (selectableBees.length > 0 || interrupted.length > 0) && (
            <div className="flex flex-wrap items-center gap-1.5">
              {visibleBees.length > 0 && (
                <Button
                  size="xs"
                  variant="secondary"
                  disabled={busy}
                  onClick={() => updateSelection(new Set(visibleBees.map((m) => m.name)))}
                >
                  {t(q ? "sw.select_visible" : "sw.bees")}
                </Button>
              )}
              {interrupted.length > 0 && (
                <Button
                  size="xs"
                  variant="secondary"
                  disabled={busy}
                  onClick={() => updateSelection(new Set(interrupted.map((m) => m.name)))}
                >
                  {t("sw.select_failed")}
                </Button>
              )}
              {selected.size > 0 && (
                <Button size="xs" variant="ghost" disabled={busy} onClick={resetBatch}>
                  {t("sw.clear_selection")}
                </Button>
              )}
              {selected.size > 0 && (
                <span className="ml-auto font-mono text-2xs tabular-nums text-text-tertiary">
                  {t("sw.selection", { n: targets.length, failed: retry.length })}
                </span>
              )}
            </div>
          )}

          {board.warnings.length > 0 && (
            <OverlapWarningsAlert warnings={board.warnings} members={board.members} />
          )}

          {pending ? (
            <>
              <p className="text-xs text-muted-foreground">{t("sw.reviewing")}</p>

              {!rowReadOnly && kinds.length > 0 && (
                <fieldset className="flex flex-col gap-2.5 rounded-xl bg-code p-3.5">
                  <legend className="sr-only">{t("sw.batch")}</legend>
                  <span className="text-xs font-medium text-foreground">{t("sw.batch")}</span>
                  <div className="grid grid-cols-1 gap-2.5 @min-[34rem]/swarm:grid-cols-2">
                    {kinds.map((kind) => (
                      <div key={kind} className="flex flex-col gap-1 text-xs">
                        <span className="text-2xs text-muted-foreground">{t(`sw.${kind}`)}</span>
                        <Picker
                          roles={board.model_roles}
                          label={`${t("sw.batch")} · ${t(`sw.${kind}`)}`}
                          model={board.models[kind] ?? "inherit"}
                          disabled={busy}
                          onChange={(model) => void commit({ type: "kind_model", kind, model })}
                        />
                      </div>
                    ))}
                  </div>
                </fieldset>
              )}

              <div className="flex flex-col gap-2.5">
                {liveOthers.map((m) => (
                  <PendingDraftCard
                    key={m.name}
                    member={m}
                    readOnly={rowReadOnly}
                    busy={busy}
                    commit={commit}
                    jump={props.jump}
                  />
                ))}
              </div>
            </>
          ) : (
            <>
              {/* 协调者置顶，底下一根发丝线自然分隔 */}
              {coordinator && matches(coordinator) && (
                <div className="border-b border-border-subtle pb-3">
                  <CleanMemberRow
                    {...props}
                    readOnly={readOnly}
                    paused={paused}
                    member={coordinator}
                    managing={managing}
                    selectable={canBatch && isSelectable(coordinator)}
                    checked={selected.has(coordinator.name)}
                    onCheck={(next) => toggleCheck(coordinator.name, next)}
                    onOpenDetails={() => setDetailMemberName(coordinator.name)}
                  />
                </div>
              )}

              {renderSection(t("sw.active"), activeMembers)}
              {renderSection(t("sw.standby"), standbyMembers)}

              {retired.length > 0 && (
                <section className="border-t border-border-subtle pt-2.5">
                  <button
                    type="button"
                    aria-expanded={showRemoved}
                    onClick={() => setShowRemoved((v) => !v)}
                    className="flex h-7 w-full items-center gap-1.5 rounded-md px-2.5 text-2xs font-medium text-text-tertiary transition-colors hover:text-foreground"
                  >
                    <span>{t("sw.removed")}</span>
                    <span className="font-mono font-normal tabular-nums">{retired.length}</span>
                    <ChevronRightIcon
                      className={cn(
                        "ml-auto size-3.5 transition-transform duration-150",
                        showRemoved && "rotate-90",
                      )}
                    />
                  </button>
                  <FoldPanel open={showRemoved}>
                    <div className="mt-1 flex flex-col">
                      {retired.map((m) => (
                        <CleanMemberRow
                          key={m.name}
                          {...props}
                          readOnly={readOnly}
                          paused={paused}
                          member={m}
                          managing={false}
                          selectable={false}
                          checked={false}
                          onCheck={() => {}}
                          onOpenDetails={() => setDetailMemberName(m.name)}
                        />
                      ))}
                    </div>
                  </FoldPanel>
                </section>
              )}
            </>
          )}
        </div>
      </div>

      {/* 成员详情与治理弹窗 */}
      <MemberDetailDialog
        {...props}
        readOnly={readOnly}
        paused={paused}
        member={detailMember}
        open={Boolean(detailMember)}
        onOpenChange={(nextOpen) => {
          if (!nextOpen) setDetailMemberName(null);
        }}
      />

      {/* 运行态吸底批量操作栏：仅在选中成员或整群挂起待恢复调度时展示 */}
      {canBatch && (selected.size > 0 || (managing && rearm)) && (
        <footer className="shrink-0 border-t border-border-subtle bg-background px-4 py-3">
          <div className="mx-auto flex w-full max-w-3xl flex-col gap-2.5">
            {stale ? (
              <div className="flex flex-wrap items-center justify-between gap-2">
                <p role="alert" className="text-xs text-warn">
                  {t("sw.selection_changed")}
                </p>
                <Button size="xs" variant="secondary" disabled={busy} onClick={resetBatch}>
                  {t("sw.clear_selection")}
                </Button>
              </div>
            ) : confirmBatchKill ? (
              <div className="flex flex-wrap items-center gap-2">
                <span className="min-w-0 flex-1 text-xs text-warn">
                  {t("sw.confirm_batch_kill", { n: targets.length })}
                </span>
                <Button
                  size="sm"
                  variant="destructive"
                  disabled={busy}
                  onClick={() => void runBatchKill()}
                >
                  {t("sw.confirm")}
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  onClick={() => setConfirmBatchKill(false)}
                >
                  {t("sw.cancel")}
                </Button>
              </div>
            ) : (
              <>
                {targets.length > 0 && (
                  <RoleModelPicker
                    ariaLabel={t("sw.model")}
                    value={batchModel}
                    displayLabel={batchModel || t("sw.keep")}
                    disabled={busy}
                    specials={[{ value: "", label: t("sw.keep"), keywords: ["keep"] }]}
                    onChange={setBatchModel}
                  />
                )}
                {coordinatorSelected && batchModel && (
                  <p className="text-xs text-warn">{t("sw.change_lead")}</p>
                )}
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <p className="min-w-0 flex-1 text-2xs leading-relaxed text-text-tertiary">
                    {retry.length > 0 || rearm ? t("sw.billing") : ""}
                  </p>
                  <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                    {!paused && !coordinatorSelected && pausable.length > 0 && (
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={busy}
                        onClick={() => void runBatchPause()}
                      >
                        {t("sw.pause_count", { n: pausable.length })}
                      </Button>
                    )}
                    {!coordinatorSelected && targets.length > 0 && (
                      <Button
                        size="sm"
                        variant="secondary"
                        disabled={!batchModel || busy}
                        onClick={() => void runBatchModel(false)}
                      >
                        {t("sw.stage")}
                      </Button>
                    )}
                    {!paused && !coordinatorSelected && targets.length > 0 && (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busy}
                        onClick={() => setConfirmBatchKill(true)}
                      >
                        {t("sw.kill_count", { n: targets.length })}
                      </Button>
                    )}
                    {(interrupted.length > 0 || rearm) && (
                      <Button
                        size="sm"
                        variant="success"
                        disabled={busy || (!retry.length && !(rearm && !batchModel))}
                        onClick={() => void runBatchModel(true)}
                      >
                        {rearm
                          ? t("sw.resume_scheduler")
                          : t("sw.resume_count", { n: retry.length })}
                      </Button>
                    )}
                  </div>
                </div>
              </>
            )}
          </div>
        </footer>
      )}

      {/* 待审吸底审批栏 */}
      {pending && !readOnly && (
        <footer className="shrink-0 border-t border-border-subtle bg-background px-4 py-3">
          <div className="mx-auto flex w-full max-w-3xl flex-col gap-2">
            {mode === "revise" && (
              <Textarea
                aria-label={t("sw.revise")}
                placeholder={t("sw.review_reason")}
                value={feedback}
                onChange={(e) => setFeedback(e.target.value)}
              />
            )}
            {mode === "cancel" && (
              <span className="text-xs text-warn">{t("sw.confirm_cancel")}</span>
            )}
            <div className="flex flex-wrap items-center gap-2">
              {mode ? (
                <>
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() =>
                      void commit(
                        mode === "cancel" ? { type: "cancel" } : { type: "revise", feedback },
                      )
                    }
                  >
                    {t("sw.confirm")}
                  </Button>
                  <Button size="sm" variant="ghost" onClick={() => setMode(null)}>
                    {t("common.back")}
                  </Button>
                </>
              ) : (
                <>
                  <Button
                    size="sm"
                    disabled={busy || !workers.length}
                    onClick={() => void commit({ type: "approve" })}
                  >
                    <CheckIcon data-icon="inline-start" />
                    {t("sw.approve")}
                  </Button>
                  <Button
                    size="sm"
                    variant="secondary"
                    disabled={busy}
                    onClick={() => setMode("revise")}
                  >
                    <RotateCcwIcon data-icon="inline-start" />
                    {t("sw.revise")}
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    className="ml-auto"
                    disabled={busy}
                    onClick={() => setMode("cancel")}
                  >
                    {t("sw.cancel")}
                  </Button>
                </>
              )}
            </div>
          </div>
        </footer>
      )}
    </div>
  );
}
