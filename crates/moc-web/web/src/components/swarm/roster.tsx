import {
  ArrowUpRightIcon,
  CheckIcon,
  ChevronRightIcon,
  CopyIcon,
  RotateCcwIcon,
  SearchIcon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { RoleModelPicker } from "@/components/chat/model-select-popover";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { type MsgKey, useT } from "@/lib/i18n";
import { compactTokens, modelName } from "@/lib/models";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import { clearSubagentFocus } from "@/store/ui";
import { BeeTile, memberBeePose } from "./bees";
import { type BoardProps, errorText, isWorker } from "./data";
import { MemberReasonBlock, OverlapWarningsAlert, parseMemberReason } from "./overview-parts";
import { CollapsibleProse, plainPreview } from "./post-body";

function Picker({
  label,
  model,
  disabled,
  className,
  onChange,
}: {
  label: string;
  model: string;
  disabled: boolean;
  className?: string;
  onChange: (model: string) => void;
}) {
  const t = useT();
  const inherit = t("sw.inherit");
  return (
    <RoleModelPicker
      ariaLabel={label}
      value={model}
      disabled={disabled}
      displayLabel={model === "inherit" ? inherit : model}
      muted={model === "inherit"}
      specials={[{ value: "inherit", label: inherit, keywords: ["inherit"] }]}
      className={className}
      onChange={onChange}
    />
  );
}

export function memberState(m: SwarmMember) {
  if (m.status === "killed") return "killed";
  if (m.suspended) return "interrupted";
  if (m.reason === "waiting_for_user" || m.proposed_model) return "user";
  if (m.queued) return "queued";
  if (m.status === "working") return "working";
  if (m.done) return "done";
  return m.status;
}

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

function isSelectable(m: SwarmMember): boolean {
  return Boolean(m.session_id) && m.status !== "killed" && (Boolean(m.kind) || m.suspended);
}

function isPausable(m: SwarmMember, phase: BoardProps["board"]["summary"]["phase"]): boolean {
  if (!m.kind || !m.session_id || m.status === "killed" || m.suspended || m.status === "stopped") {
    return false;
  }
  return phase === "running";
}

function MemberRow({
  board,
  member: m,
  readOnly,
  paused,
  busy,
  commit,
  jump,
  open,
  onToggle,
  selectable,
  checked,
  onCheck,
}: BoardProps & {
  paused: boolean;
  member: SwarmMember;
  open: boolean;
  onToggle: () => void;
  selectable?: boolean;
  checked?: boolean;
  onCheck?: (next: boolean) => void;
}) {
  const t = useT();
  const cwd = useTranscript((s) => s.bySession[board.summary.root_id]?.info.cwd);
  const [confirm, setConfirm] = useState(false);
  const [briefOpen, setBriefOpen] = useState(false);
  const [briefCollapsible, setBriefCollapsible] = useState(false);
  const [writesExpanded, setWritesExpanded] = useState(false);
  const [copiedBrief, setCopiedBrief] = useState(false);
  const phase = board.summary.phase;
  const pending = phase === "pending";
  const rowReadOnly = readOnly || paused;
  const editable = !rowReadOnly && m.status !== "killed" && Boolean(m.kind) && phase !== "planning";
  const canPause = !rowReadOnly && isPausable(m, phase);
  // 整群暂停时后端仍允许 Batch { resume: true } 恢复挂起成员或协调者，因此仅受真实 readOnly 约束。
  const canResume =
    !readOnly &&
    m.status !== "killed" &&
    m.suspended &&
    phase !== "pending" &&
    phase !== "planning" &&
    phase !== "off";
  const pauseMember = async () => {
    const ok = await commit({ type: "batch_pause", names: [m.name] });
    if (ok) toast.success(t("sw.batch_paused", { n: 1 }));
  };
  const resumeMember = async () => {
    const ok = await commit({ type: "batch", names: [m.name], model: null, resume: true });
    if (ok) toast.success(t("sw.resuming"));
  };
  const root = board.summary.root_id;
  const enter = () => {
    if (!m.session_id) return;
    if (m.kind) navigateToSubagent(root, m.session_id);
    else clearSubagentFocus(root);
  };
  const source = t(`sw.${m.source}` as MsgKey);
  const st = memberState(m);
  const isWorking = st === "working";
  const isWarn = st === "interrupted" || st === "user";
  const extraChannels = Array.from(new Set(m.channels)).filter((c) => c && c !== "main");
  const allChannels = Array.from(new Set(["main", ...m.channels]));
  const previewLine =
    (m.suspended && m.reason ? parseMemberReason(m.reason, cwd).headline : "") ||
    (m.reason && m.reason !== "waiting_for_user"
      ? parseMemberReason(m.reason, cwd).headline
      : "") ||
    m.activity ||
    plainPreview(m.brief, 240);
  const maxVisibleWrites = 8;
  const visibleWrites =
    writesExpanded || m.writes.length <= maxVisibleWrites
      ? m.writes
      : m.writes.slice(0, maxVisibleWrites);
  const hiddenWrites = m.writes.length - visibleWrites.length;

  const headerButton = (
    <button
      type="button"
      aria-expanded={open}
      onClick={onToggle}
      className={cn(
        "grid min-w-0 flex-1 grid-cols-[50px_minmax(0,1fr)] items-start gap-x-3 rounded-xl text-left",
        selectable ? "py-2.5 pr-2.5" : "w-full p-2.5",
      )}
    >
      <BeeTile
        name={m.name}
        pose={memberBeePose(m)}
        size="md"
        statusDot={isWarn ? "warn" : isWorking ? "working" : st === "done" ? "done" : null}
      />

      <span className="flex min-w-0 flex-col gap-0.5">
        <span className="flex min-w-0 items-center gap-2">
          <strong className="truncate text-sm font-semibold text-foreground">@{m.name}</strong>
          {m.session_id && <MemberStatus member={m} />}
          <span className="ml-auto flex shrink-0 items-center gap-1.5 font-mono text-2xs tabular-nums text-text-tertiary">
            <span className="hidden truncate @min-[28rem]/swarm:inline" title={m.model}>
              {modelName(m.model)}
            </span>
            {m.tokens > 0 && (
              <span title={`${m.tokens.toLocaleString()} tokens`}>· {compactTokens(m.tokens)}</span>
            )}
            <ChevronRightIcon
              className={cn(
                "size-3.5 text-text-tertiary transition-transform duration-150",
                open && "rotate-90",
              )}
            />
          </span>
        </span>

        <span className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
          <span>
            {t(`sw.${m.kind ?? "coordinator"}`)}
            {m.group && ` · ${m.group}`}
          </span>
          {m.kind && m.writes.length > 0 && (
            <span className="rounded-md bg-accent px-1.5 py-px font-mono text-2xs text-text-tertiary">
              {m.writes.length} {m.writes.length === 1 ? "path" : "paths"}
            </span>
          )}
          {extraChannels.length > 0 && (
            <span className="rounded-md bg-accent px-1.5 py-px font-mono text-2xs text-text-tertiary">
              {extraChannels.map((c) => `#${c}`).join(" ")}
            </span>
          )}
        </span>

        {!open &&
          previewLine &&
          (isWorking ? (
            <span className="mt-0.5 block truncate text-xs" title={previewLine}>
              <Shimmer as="span">{previewLine}</Shimmer>
            </span>
          ) : (
            <span
              title={previewLine}
              className={cn(
                "mt-0.5 block truncate text-xs",
                isWarn ? "text-warn" : "text-muted-foreground",
              )}
            >
              {previewLine}
            </span>
          ))}
      </span>
    </button>
  );

  return (
    <article
      className={cn(
        "rounded-xl transition-colors [overflow-wrap:anywhere]",
        open || checked ? "bg-card ring-1 ring-inset ring-border-subtle" : "hover:bg-surface-hover",
        m.status === "killed" && "opacity-65",
      )}
    >
      {/* 紧凑主行：多选框（按需） + 2× 像素蜂 + 姓名/状态 + 模型/紧凑用量 + 折叠箭头 */}
      {selectable ? (
        <div className="flex items-start gap-2">
          <Checkbox
            aria-label={`@${m.name}`}
            checked={Boolean(checked)}
            disabled={busy}
            className="mt-4 ml-2.5 shrink-0"
            onCheckedChange={(val) => onCheck?.(val === true)}
          />
          {headerButton}
        </div>
      ) : (
        headerButton
      )}

      {/* 渐进披露详情区：告警与操作置顶、范围与元数据居中、排版简报默认折叠不撑爆视口 */}
      <FoldPanel open={open}>
        <div className="flex flex-col gap-3 border-t border-border-subtle px-3.5 py-3 text-xs">
          {m.proposed_model && (
            <Alert variant="warning">
              <AlertTitle>{t("sw.proposal")}</AlertTitle>
              <AlertDescription>{m.proposed_model}</AlertDescription>
              {editable && (
                <div className="col-start-2 flex gap-1.5 pt-1">
                  {([true, false] as const).map((accept) => (
                    <Button
                      key={String(accept)}
                      size="xs"
                      variant="secondary"
                      disabled={busy}
                      onClick={() => void commit({ type: "decide_model", name: m.name, accept })}
                    >
                      {t(accept ? "sw.yes" : "sw.no")}
                    </Button>
                  ))}
                </div>
              )}
            </Alert>
          )}

          {m.session_id && m.reason && m.reason !== "waiting_for_user" && (
            <div className="rounded-lg bg-destructive/10 px-3 py-2">
              <MemberReasonBlock reason={m.reason} cwd={cwd} tone="destructive" />
            </div>
          )}

          {m.session_id && m.activity && (
            <p className="text-xs leading-relaxed text-muted-foreground">{m.activity}</p>
          )}

          {/* 模型配置与会话操作置顶，展开即可操作，不受下方提示词长度干扰 */}
          <div className="flex flex-col gap-1.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-2xs font-medium text-text-tertiary">
                {t("sw.model_title")} · {source}
              </span>
              {m.session_id && (
                <div className="flex flex-wrap items-center gap-1.5">
                  {canResume && (
                    <Button
                      variant="success"
                      size="xs"
                      disabled={busy}
                      onClick={() => void resumeMember()}
                    >
                      {t("sw.paused_resume")}
                    </Button>
                  )}
                  {canPause && (
                    <Button
                      variant="secondary"
                      size="xs"
                      disabled={busy}
                      onClick={() => void pauseMember()}
                    >
                      {t("sw.pause")}
                    </Button>
                  )}
                  <Button variant="secondary" size="xs" onClick={enter}>
                    <ArrowUpRightIcon data-icon="inline-start" />
                    {t(m.kind ? "sw.enter" : "sw.back")}
                  </Button>
                  {editable &&
                    !pending &&
                    (confirm ? (
                      <>
                        <span className="text-xs text-warn">{t("sw.confirm_kill")}</span>
                        <Button
                          variant="destructive"
                          size="xs"
                          disabled={busy}
                          onClick={() => void commit({ type: "kill", name: m.name })}
                        >
                          {t("sw.kill")}
                        </Button>
                        <Button variant="ghost" size="xs" onClick={() => setConfirm(false)}>
                          {t("sw.cancel")}
                        </Button>
                      </>
                    ) : (
                      <Button variant="ghost" size="xs" onClick={() => setConfirm(true)}>
                        {t("sw.kill")}
                      </Button>
                    ))}
                </div>
              )}
            </div>
            {editable ? (
              <Picker
                label={`${t("sw.model")} · ${m.name}`}
                disabled={busy}
                model={m.next_model ?? m.model}
                onChange={(model) => void commit({ type: "model", name: m.name, model })}
              />
            ) : (
              <span className="font-mono text-xs text-foreground">{m.model}</span>
            )}
            {m.next_model && (
              <p className="text-xs text-muted-foreground">
                {m.model} → {t("sw.next")} {m.next_model}
              </p>
            )}
          </div>

          {m.kind && (
            <div className="flex flex-col gap-2">
              <div className="flex flex-col gap-1">
                <span className="text-2xs font-medium text-text-tertiary">{t("sw.writes")}</span>
                {m.writes.length > 0 ? (
                  <div className="flex flex-wrap items-center gap-1">
                    {visibleWrites.map((path) => (
                      <code
                        key={path}
                        className="rounded-md bg-code px-1.5 py-0.5 font-mono text-2xs text-foreground break-all"
                      >
                        {path}
                      </code>
                    ))}
                    {hiddenWrites > 0 && (
                      <button
                        type="button"
                        onClick={() => setWritesExpanded(true)}
                        className="rounded-md bg-accent px-1.5 py-0.5 font-mono text-2xs text-muted-foreground transition-colors hover:text-foreground"
                      >
                        +{hiddenWrites}
                      </button>
                    )}
                    {writesExpanded && m.writes.length > maxVisibleWrites && (
                      <button
                        type="button"
                        onClick={() => setWritesExpanded(false)}
                        className="px-1 text-2xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                      >
                        {t("sw.shorten")}
                      </button>
                    )}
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
                      <dd className="min-w-0 text-foreground">
                        <CollapsibleProse
                          text={m.dependencies}
                          jump={jump}
                          maxHeightClass="max-h-16"
                          maxLines={3}
                          charBudget={160}
                          className="text-xs leading-relaxed text-foreground"
                          toggleClassName="text-2xs"
                        />
                      </dd>
                    </div>
                  )}
                  {m.acceptance && (
                    <div className="contents">
                      <dt className="text-text-tertiary">{t("sw.acceptance")}</dt>
                      <dd className="min-w-0 text-foreground">
                        <CollapsibleProse
                          text={m.acceptance}
                          jump={jump}
                          maxHeightClass="max-h-16"
                          maxLines={3}
                          charBudget={160}
                          className="text-xs leading-relaxed text-foreground"
                          toggleClassName="text-2xs"
                        />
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
            <div className="flex flex-col gap-1.5 rounded-lg bg-code px-3 py-2.5">
              <div className="flex items-center gap-2">
                <span className="text-2xs font-medium text-text-tertiary">{t("sw.brief")}</span>
                <div className="ml-auto flex items-center gap-1.5">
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
                  {briefCollapsible && (
                    <button
                      type="button"
                      aria-expanded={briefOpen}
                      onClick={() => setBriefOpen((v) => !v)}
                      className="text-2xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                    >
                      {t(briefOpen ? "sw.shorten" : "sw.expand_full")}
                    </button>
                  )}
                </div>
              </div>
              <CollapsibleProse
                text={m.brief}
                jump={jump}
                maxHeightClass="max-h-24"
                maxLines={4}
                charBudget={220}
                expanded={briefOpen}
                onExpandedChange={setBriefOpen}
                onCollapsibleChange={setBriefCollapsible}
                hideToggle
                className="text-xs leading-relaxed text-foreground"
              />
            </div>
          )}

          {m.session_id && (
            <div className="flex flex-wrap gap-x-2.5 gap-y-0.5 border-t border-border-subtle pt-2 font-mono text-2xs tabular-nums text-text-tertiary">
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
      </FoldPanel>
    </article>
  );
}

export function Roster(props: BoardProps & { paused?: boolean; selectSignal?: number }) {
  const { board, busy, commit, readOnly, selectSignal = 0 } = props;
  const paused = props.paused ?? board.summary.paused;
  const rowReadOnly = readOnly || paused;
  const rowProps = { ...props, readOnly, paused };
  const t = useT();
  const pending = board.summary.phase === "pending";
  const [query, setQuery] = useState("");
  const [showRemoved, setShowRemoved] = useState(false);
  const [mode, setMode] = useState<"revise" | "cancel" | null>(null);
  const [feedback, setFeedback] = useState("");
  // 待审草案默认展开全部任务成员以便逐项核对简报与写入范围；运行态默认紧凑折叠。
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set(pending ? board.members.filter((m) => m.kind).map((m) => m.name) : []),
  );
  const [selected, setSelected] = useState<Set<string>>(() => new Set());
  const [selectionVersion, setSelectionVersion] = useState<number | null>(null);
  const [batchModel, setBatchModel] = useState("");
  const [confirmBatchKill, setConfirmBatchKill] = useState(false);
  const lastSignal = useRef(0);

  const workers = board.members.filter(isWorker);
  const kinds = useMemo(
    () => Array.from(new Set(workers.flatMap((m) => (m.kind ? [m.kind] : [])))),
    [workers],
  );

  const q = query.trim().toLowerCase();
  const matches = (m: SwarmMember) =>
    !q ||
    `${m.name} ${m.kind ?? "coordinator"} ${m.group} ${m.model} ${m.brief} ${m.activity ?? ""} ${m.writes.join(" ")}`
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

  useEffect(() => {
    if (!selectSignal || selectSignal === lastSignal.current) return;
    lastSignal.current = selectSignal;
    const next = board.members.filter((m) => isSelectable(m) && m.suspended);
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
      resetBatch();
    }
  };

  const runBatchPause = async () => {
    const ok = await commit({
      type: "batch_pause",
      names: pausable.map((m) => m.name),
    });
    if (ok) {
      toast.success(t("sw.batch_paused", { n: pausable.length }));
      resetBatch();
    }
  };

  const runBatchKill = async () => {
    const ok = await commit({
      type: "batch_kill",
      names: targets.map((m) => m.name),
    });
    if (ok) {
      toast.success(t("sw.batch_killed", { n: targets.length }));
      resetBatch();
    }
  };

  const isActiveMember = (m: SwarmMember) => {
    const st = memberState(m);
    return st === "working" || st === "interrupted" || st === "user" || st === "queued";
  };
  const activeMembers = pending ? liveOthers : liveOthers.filter(isActiveMember);
  const standbyMembers = pending ? [] : liveOthers.filter((m) => !isActiveMember(m));

  const visibleIds = [
    ...(coordinator && matches(coordinator) ? [coordinator.name] : []),
    ...liveOthers.map((m) => m.name),
    ...(showRemoved ? retired.map((m) => m.name) : []),
  ];
  const primaryIds = pending ? liveOthers.map((m) => m.name) : visibleIds;
  const allExpanded = primaryIds.length > 0 && primaryIds.every((id) => expanded.has(id));

  const toggleOne = (name: string) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });
  };

  const toggleAll = () => {
    setExpanded(allExpanded ? new Set() : new Set(visibleIds));
  };

  const renderSection = (label: string, list: SwarmMember[]) => {
    if (!list.length) return null;
    return (
      <section className="flex flex-col gap-1.5">
        <div className="flex items-center gap-1.5 px-1">
          <h3 className="text-2xs font-semibold uppercase tracking-wide text-text-tertiary">
            {label}
          </h3>
          <span className="font-mono text-2xs tabular-nums text-text-tertiary">{list.length}</span>
        </div>
        <div className="flex flex-col gap-1.5">
          {list.map((m) => (
            <MemberRow
              key={m.name}
              {...rowProps}
              member={m}
              open={expanded.has(m.name)}
              onToggle={() => toggleOne(m.name)}
              selectable={canBatch && isSelectable(m)}
              checked={selected.has(m.name)}
              onCheck={(next) => toggleCheck(m.name, next)}
            />
          ))}
        </div>
      </section>
    );
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3.5">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-4">
          {/* 搜索与全局展开控制 */}
          <div className="flex flex-wrap items-center gap-2">
            <div className="relative flex min-w-36 flex-1 items-center">
              <SearchIcon className="pointer-events-none absolute left-2.5 size-3.5 text-text-tertiary" />
              <Input
                type="search"
                className="h-8 w-full pl-8 text-xs"
                aria-label={t("sw.search_members")}
                placeholder={t("sw.search_members")}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </div>
            <Button size="xs" variant="ghost" onClick={toggleAll}>
              {t(allExpanded ? "sw.collapse_all" : "sw.expand_all")}
            </Button>
          </div>

          {/* 快捷多选条（运行态/已暂停可批量操作时展示） */}
          {canBatch && (selectableBees.length > 0 || interrupted.length > 0) && (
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

          <p className="text-xs leading-relaxed text-muted-foreground">
            {t(pending ? "sw.reviewing" : "sw.shared")}
          </p>

          {board.warnings.length > 0 && (
            <OverlapWarningsAlert warnings={board.warnings} members={board.members} />
          )}

          {pending && !rowReadOnly && kinds.length > 0 && (
            <fieldset className="flex flex-col gap-2.5 rounded-xl bg-code p-3.5 ring-1 ring-inset ring-border-subtle">
              <legend className="sr-only">{t("sw.batch")}</legend>
              <span className="text-xs font-medium text-foreground">{t("sw.batch")}</span>
              <div className="grid grid-cols-1 gap-2.5 @min-[34rem]/swarm:grid-cols-2">
                {kinds.map((kind) => (
                  <div key={kind} className="flex flex-col gap-1 text-xs">
                    <span className="text-2xs text-muted-foreground">{t(`sw.${kind}`)}</span>
                    <Picker
                      label={`${t("sw.batch")} · ${t(`sw.${kind}`)}`}
                      model={board.models[kind] ?? "inherit"}
                      disabled={busy}
                      className="bg-background/80 hover:bg-background"
                      onChange={(model) => void commit({ type: "kind_model", kind, model })}
                    />
                  </div>
                ))}
              </div>
            </fieldset>
          )}

          {/* 协调者置顶分隔 */}
          {coordinator && matches(coordinator) && (
            <div className="border-b border-border-subtle pb-3">
              <MemberRow
                {...rowProps}
                member={coordinator}
                open={expanded.has(coordinator.name)}
                onToggle={() => toggleOne(coordinator.name)}
                selectable={canBatch && isSelectable(coordinator)}
                checked={selected.has(coordinator.name)}
                onCheck={(next) => toggleCheck(coordinator.name, next)}
              />
            </div>
          )}

          {pending ? (
            renderSection(t("sw.members"), activeMembers)
          ) : (
            <>
              {renderSection(t("sw.active"), activeMembers)}
              {renderSection(t("sw.standby"), standbyMembers)}
            </>
          )}

          {retired.length > 0 && (
            <section className="border-t border-border-subtle pt-2.5">
              <button
                type="button"
                aria-expanded={showRemoved}
                onClick={() => setShowRemoved((v) => !v)}
                className="flex h-7 w-full items-center gap-1.5 rounded-md px-1 text-2xs font-semibold uppercase tracking-wide text-text-tertiary transition-colors hover:text-foreground"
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
                <div className="mt-1.5 flex flex-col gap-1.5">
                  {retired.map((m) => (
                    <MemberRow
                      key={m.name}
                      {...rowProps}
                      member={m}
                      open={expanded.has(m.name)}
                      onToggle={() => toggleOne(m.name)}
                    />
                  ))}
                </div>
              </FoldPanel>
            </section>
          )}
        </div>
      </div>

      {/* 运行态吸底批量操作栏：选中成员或整群挂起待恢复调度时展示 */}
      {canBatch && (selected.size > 0 || rearm) && (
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

      {/* 待审吸底审批栏：清晰顶部分隔线，与 PlanReviewFooter 风格一致 */}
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
