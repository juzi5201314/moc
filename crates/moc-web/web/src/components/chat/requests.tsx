// core 发来的工具授权反向请求，以极简流式块停在对话流末尾，处理完即消失。
// 遵循 DESIGN.md：去卡片外框、2px 左线标示挂起态、严格左缘对齐、无描边 bg-code 代码卡。

import { CheckIcon, ChevronDownIcon, ShieldAlertIcon } from "lucide-react";
import { Fragment, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { CopyButton } from "@/components/chat/tool-views";
import { DiffFile } from "@/components/panels/diff-file";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useT } from "@/lib/i18n";
import { toolDisplayName } from "@/lib/tool-view";
import { cn } from "@/lib/utils";
import type {
  PermissionOption,
  PermissionRequestParams,
  PermissionScope,
  PermissionSpanTarget,
  PermissionTextSpan,
} from "@/protocol/types";
import { resolvePermission, useTranscript } from "@/store/transcript";

const OPTION_ORDER: Record<PermissionOption["kind"], number> = {
  allow_once: 0,
  allow_session: 1,
  reject_once: 2,
};

const DANGEROUS_OPTION_ORDER: Record<PermissionOption["kind"], number> = {
  reject_once: 0,
  allow_once: 1,
  allow_session: 2,
};

interface ShellChainStep {
  text: string;
  /** trimmed 文本在原始 command 中的 Unicode 标量值起止下标（左闭右开）。 */
  start: number;
  end: number;
}

/** 将字符串每个 Unicode 标量值下标映射到 UTF-16 索引表（长度 = charCount + 1）。 */
function charToUtf16Table(text: string): number[] {
  const table: number[] = [];
  let utf16 = 0;
  for (const ch of text) {
    table.push(utf16);
    utf16 += ch.length;
  }
  table.push(utf16);
  return table;
}

/** UTF-16 偏移转 Unicode 标量值下标（命令通常很短，线性计数即可）。 */
function utf16ToCharCount(text: string, utf16End: number): number {
  let chars = 0;
  let i = 0;
  while (i < utf16End && i < text.length) {
    const code = text.codePointAt(i) ?? 0;
    i += code > 0xffff ? 2 : 1;
    chars++;
  }
  return chars;
}

/**
 * 将单行由顶层 `&&` 连接的复合命令拆成逻辑步骤并保留各自在原文中的字符区间；
 * 跳过引号、转义与括号嵌套内的 `&&`，已含换行或无法拆成多段时返回 null。
 */
function splitShellChainSpans(command: string): ShellChainStep[] | null {
  if (command.includes("\n")) return null;
  const parts: ShellChainStep[] = [];
  let quote: "'" | '"' | null = null;
  let parenDepth = 0;
  let braceDepth = 0;
  let start = 0;

  const pushSegment = (rawStart: number, rawEnd: number): boolean => {
    let left = rawStart;
    let right = rawEnd;
    while (left < right && /\s/.test(command[left])) left++;
    while (right > left && /\s/.test(command[right - 1])) right--;
    if (left >= right) return false;
    parts.push({
      text: command.slice(left, right),
      start: utf16ToCharCount(command, left),
      end: utf16ToCharCount(command, right),
    });
    return true;
  };

  for (let i = 0; i < command.length; i++) {
    const ch = command[i];
    if (quote === "'") {
      if (ch === "'") quote = null;
      continue;
    }
    if (quote === '"') {
      if (ch === "\\") {
        i++;
      } else if (ch === '"') {
        quote = null;
      }
      continue;
    }
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
    } else if (ch === "(") {
      parenDepth++;
    } else if (ch === ")") {
      parenDepth = Math.max(0, parenDepth - 1);
    } else if (ch === "{") {
      braceDepth++;
    } else if (ch === "}") {
      braceDepth = Math.max(0, braceDepth - 1);
    } else if (
      parenDepth === 0 &&
      braceDepth === 0 &&
      ch === "&" &&
      command[i + 1] === "&" &&
      command[i + 2] !== "&"
    ) {
      if (!pushSegment(start, i)) return null;
      start = i + 2;
      i++;
    }
  }

  if (parts.length === 0) return null;
  if (!pushSegment(start, command.length)) return null;
  return parts;
}

/**
 * 将单行由顶层 `&&` 连接的复合命令拆成逻辑步骤便于审阅；
 * 跳过引号、转义与括号嵌套内的 `&&`，已含换行或无法拆成多段时返回 null。
 */
export function splitShellChain(command: string): string[] | null {
  const steps = splitShellChainSpans(command);
  return steps ? steps.map((step) => step.text) : null;
}

function renderHighlighted(text: string, snippet?: string | null): ReactNode {
  if (!snippet) return text;
  const first = text.indexOf(snippet);
  if (first === -1) return text;

  const nodes: ReactNode[] = [];
  let cursor = 0;
  let match = first;
  while (match !== -1) {
    if (match > cursor) nodes.push(text.slice(cursor, match));
    nodes.push(
      <mark
        key={match}
        className="rounded bg-destructive/10 py-px font-medium text-destructive underline decoration-destructive/40 underline-offset-4"
      >
        {snippet}
      </mark>,
    );
    cursor = match + snippet.length;
    match = text.indexOf(snippet, cursor);
  }
  if (cursor < text.length) nodes.push(text.slice(cursor));
  return nodes;
}

interface ScopedRenderOptions {
  /** 当前展示文本在宿主文本中的起始 Unicode 字符偏移。 */
  baseOffset: number;
  target: PermissionSpanTarget;
  scopes: readonly PermissionScope[];
  activeScope: PermissionScope | undefined;
  lockedScopeId: string | null;
  dangerous: boolean;
  fallbackHighlight?: string | null;
  onPreviewScope: (id: string | null) => void;
  onLockScope: (id: string) => void;
}

function clampSpan(
  span: PermissionTextSpan | null | undefined,
  baseOffset: number,
  charLen: number,
): [number, number] | null {
  if (!span) return null;
  const start = Math.max(0, span.start - baseOffset);
  const end = Math.min(charLen, span.end - baseOffset);
  return start < end ? [start, end] : null;
}

/**
 * 按 core 下发的字符区间渲染可悬停预览、可点击锁定的命令/路径片段。
 * 选中较宽前缀时，被通配覆盖的尾部降透明呈现，直觉展示“保留前缀 + * 通配”。
 */
function renderScopedText(text: string, opts: ScopedRenderOptions): ReactNode {
  const targetScopes = opts.scopes.filter((scope) => scope.target === opts.target);
  if (targetScopes.length === 0) {
    return renderHighlighted(text, opts.fallbackHighlight);
  }

  const utf16 = charToUtf16Table(text);
  const charLen = utf16.length - 1;

  const activeHl =
    opts.activeScope?.target === opts.target
      ? clampSpan(opts.activeScope.highlight, opts.baseOffset, charLen)
      : null;

  // 默认最窄档的完整高亮范围，用来标识“处于完整目标内但位于当前通配高亮之外的尾部”。
  const fullHl = clampSpan(targetScopes[0]?.highlight, opts.baseOffset, charLen);

  const triggers: { start: number; end: number; scope: PermissionScope }[] = [];
  for (const scope of targetScopes) {
    const local = clampSpan(scope.trigger, opts.baseOffset, charLen);
    if (local) {
      triggers.push({ start: local[0], end: local[1], scope });
    }
  }

  if (!activeHl && triggers.length === 0) {
    return renderHighlighted(text, opts.fallbackHighlight);
  }

  const cutSet = new Set<number>([0, charLen]);
  if (activeHl) {
    cutSet.add(activeHl[0]);
    cutSet.add(activeHl[1]);
  }
  if (fullHl) {
    cutSet.add(fullHl[0]);
    cutSet.add(fullHl[1]);
  }
  for (const t of triggers) {
    cutSet.add(t.start);
    cutSet.add(t.end);
  }
  const cuts = Array.from(cutSet).sort((a, b) => a - b);

  const highlightClass = opts.dangerous
    ? "bg-destructive/10 font-medium text-destructive underline decoration-destructive/40 underline-offset-4"
    : "bg-brand/10 font-medium text-foreground underline decoration-brand/40 underline-offset-4";
  const triggerHoverClass = opts.dangerous
    ? "hover:bg-destructive/15 focus-visible:bg-destructive/15"
    : "hover:bg-foreground/[0.08] focus-visible:bg-foreground/[0.08]";

  const nodes: ReactNode[] = [];
  for (let i = 0; i < cuts.length - 1; i++) {
    const segStart = cuts[i];
    const segEnd = cuts[i + 1];
    if (segStart >= segEnd) continue;
    const slice = text.slice(utf16[segStart], utf16[segEnd]);
    const inActive = activeHl !== null && segStart >= activeHl[0] && segEnd <= activeHl[1];
    const activeEdges = cn(
      inActive && activeHl && segStart === activeHl[0] && "rounded-l",
      inActive && activeHl && segEnd === activeHl[1] && "rounded-r",
    );
    const inWildcardTail =
      !inActive && fullHl !== null && segStart >= fullHl[0] && segEnd <= fullHl[1];
    const trigger = triggers.find((t) => segStart >= t.start && segEnd <= t.end);

    if (trigger) {
      const { scope } = trigger;
      const locked = opts.lockedScopeId === scope.id;
      const tip = scope.summary ? `${scope.label} (${scope.summary})` : scope.label;
      const content = (
        <button
          key={`${segStart}-${segEnd}`}
          type="button"
          aria-pressed={locked}
          data-scope-id={scope.id}
          title={tip}
          onMouseEnter={() => opts.onPreviewScope(scope.id)}
          onMouseLeave={() => opts.onPreviewScope(null)}
          onFocus={() => opts.onPreviewScope(scope.id)}
          onBlur={() => opts.onPreviewScope(null)}
          onClick={() => opts.onLockScope(scope.id)}
          className={cn(
            "inline cursor-pointer border-0 bg-transparent px-0 py-px font-mono text-mono leading-5 transition-colors outline-none",
            inActive
              ? cn(highlightClass, activeEdges)
              : inWildcardTail
                ? "rounded-sm opacity-45 underline decoration-dotted decoration-current/45 underline-offset-4"
                : "rounded-sm underline decoration-dotted decoration-current/35 underline-offset-4",
            triggerHoverClass,
          )}
        >
          {slice}
        </button>
      );
      if (inActive) {
        nodes.push(
          <mark key={`m-${segStart}-${segEnd}`} className="bg-transparent text-inherit">
            {content}
          </mark>,
        );
      } else {
        nodes.push(content);
      }
      continue;
    }

    if (inActive) {
      nodes.push(
        <mark key={`${segStart}-${segEnd}`} className={cn("py-px", highlightClass, activeEdges)}>
          {slice}
        </mark>,
      );
    } else if (inWildcardTail) {
      nodes.push(
        <span key={`${segStart}-${segEnd}`} className="opacity-45">
          {slice}
        </span>,
      );
    } else {
      nodes.push(slice);
    }
  }
  return nodes;
}

function PermissionCommand({
  command,
  highlight,
  scopes,
  activeScope,
  lockedScopeId,
  dangerous,
  onPreviewScope,
  onLockScope,
}: {
  command: string;
  highlight?: string | null;
  scopes: readonly PermissionScope[];
  activeScope: PermissionScope | undefined;
  lockedScopeId: string | null;
  dangerous: boolean;
  onPreviewScope: (id: string | null) => void;
  onLockScope: (id: string) => void;
}) {
  const t = useT();
  const [raw, setRaw] = useState(false);
  const preRef = useRef<HTMLPreElement>(null);
  const steps = useMemo(() => {
    const parts = splitShellChainSpans(command);
    if (!parts) return null;
    // 命中片段本身跨过 `&&` 时保持原文，避免丢高亮。
    if (
      highlight &&
      command.includes(highlight) &&
      !parts.some((p) => p.text.includes(highlight))
    ) {
      return null;
    }
    return parts;
  }, [command, highlight]);

  const showSteps = steps !== null && !raw;

  // biome-ignore lint/correctness/useExhaustiveDependencies: 命令、高亮或展示模式改变后需重新测量 DOM 并定位
  useEffect(() => {
    const pre = preRef.current;
    const mark = pre?.querySelector("mark");
    if (pre && mark) {
      // 只滚动命令预览，让长脚本的触发点可见，不移动会话页面。
      pre.scrollTop = Math.max(0, mark.offsetTop - pre.offsetTop - pre.clientHeight / 2);
    }
  }, [command, highlight, showSteps]);

  return (
    <div className="group relative overflow-hidden rounded-xl bg-code">
      <pre
        key={showSteps ? "steps" : "raw"}
        ref={preRef}
        className="moc-fade-in max-h-56 overflow-auto px-3 py-2.5 pr-12 font-mono text-mono leading-5 whitespace-pre-wrap [overflow-wrap:anywhere] text-muted-foreground"
      >
        {showSteps
          ? steps.map((step, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: 只读命令快照，段序即身份
              <Fragment key={index}>
                {index > 0 && "\n"}
                {index > 0 && <span className="select-none text-text-tertiary">&& </span>}
                {renderScopedText(step.text, {
                  baseOffset: step.start,
                  target: "command",
                  scopes,
                  activeScope,
                  lockedScopeId,
                  dangerous,
                  fallbackHighlight: highlight,
                  onPreviewScope,
                  onLockScope,
                })}
              </Fragment>
            ))
          : renderScopedText(command, {
              baseOffset: 0,
              target: "command",
              scopes,
              activeScope,
              lockedScopeId,
              dangerous,
              fallbackHighlight: highlight,
              onPreviewScope,
              onLockScope,
            })}
      </pre>
      <div className="absolute top-1.5 right-1.5 flex items-center gap-0.5 rounded-md bg-code/90 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100">
        {steps !== null && (
          <button
            type="button"
            onClick={() => setRaw((value) => !value)}
            className="h-6 rounded-md px-1.5 font-sans text-2xs text-text-tertiary transition-colors hover:text-foreground outline-none"
          >
            {raw ? t("req.formatted") : t("req.raw")}
          </button>
        )}
        <CopyButton text={command} />
      </div>
    </div>
  );
}

function optionClass(kind: PermissionOption["kind"], dangerous: boolean): string {
  const primary = dangerous ? kind === "reject_once" : kind === "allow_once";
  if (primary) {
    return "bg-primary font-medium text-primary-foreground hover:bg-primary/90 focus-visible:bg-primary/90";
  }
  if (dangerous && kind === "allow_once") {
    return "bg-destructive/10 font-medium text-destructive hover:bg-destructive/15 focus-visible:bg-destructive/15";
  }
  if (!dangerous && kind === "allow_session") {
    return "bg-accent font-medium text-foreground hover:bg-accent/80 focus-visible:bg-accent/80";
  }
  return "text-muted-foreground hover:bg-surface-hover hover:text-foreground focus-visible:bg-surface-hover focus-visible:text-foreground";
}

function ScopedSessionButton({
  option,
  dangerous,
  sessionScopes,
  persistScopes,
  lockedScope,
  previewScope,
  onPreviewScope,
  onLockScope,
  onSubmit,
}: {
  option: PermissionOption;
  dangerous: boolean;
  sessionScopes: readonly PermissionScope[];
  persistScopes: readonly PermissionScope[];
  lockedScope: PermissionScope;
  previewScope: PermissionScope | undefined;
  onPreviewScope: (id: string | null) => void;
  onLockScope: (id: string) => void;
  onSubmit: (scopeId: string) => void;
}) {
  const t = useT();
  const displayScope = previewScope ?? lockedScope;
  const isPreviewing = previewScope !== undefined && previewScope.id !== lockedScope.id;
  const tone = optionClass(option.kind, dangerous);

  // 永久允许快捷项优先绑定当前锁定的范围档位；若当前锁定为不可持久化的单文件目标，则回退到最近安全目录档位。
  const activePersistScopes = useMemo(() => {
    if (persistScopes.length === 0) return [];
    const direct = persistScopes.filter((s) => s.for_scope_id === lockedScope.id);
    if (direct.length > 0) return direct;
    const firstGroupId = persistScopes[0]?.for_scope_id;
    return firstGroupId
      ? persistScopes.filter((s) => s.for_scope_id === firstGroupId)
      : persistScopes.slice(0, 2);
  }, [persistScopes, lockedScope.id]);
  const persistRule = activePersistScopes[0]?.persist_rule ?? activePersistScopes[0]?.summary;

  return (
    <div className="inline-flex max-w-full items-center">
      <button
        type="button"
        title={displayScope.summary ?? displayScope.label}
        className={cn(
          "inline-flex h-7 min-w-0 max-w-80 items-center justify-center rounded-l-md px-2.5 text-xs transition-colors outline-none",
          tone,
          isPreviewing && "opacity-75",
        )}
        onClick={() => onSubmit(lockedScope.id)}
      >
        <span className="truncate">{displayScope.label}</span>
      </button>
      <DropdownMenu
        onOpenChange={(open) => {
          if (!open) onPreviewScope(null);
        }}
      >
        <DropdownMenuTrigger asChild>
          <button
            type="button"
            aria-label={t("req.choose_scope")}
            className={cn(
              "inline-flex h-7 w-8 shrink-0 items-center justify-center rounded-r-md border-l border-border-subtle/70 text-xs transition-colors outline-none",
              tone,
            )}
          >
            <ChevronDownIcon className="size-3" />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="start"
          className="max-w-[min(24rem,var(--radix-dropdown-menu-content-available-width))] min-w-56"
          onCloseAutoFocus={(event) => event.preventDefault()}
        >
          {activePersistScopes.length > 0 && (
            <DropdownMenuLabel className="px-2 py-1 font-normal text-2xs text-text-tertiary">
              {t("req.session_scopes")}
            </DropdownMenuLabel>
          )}
          {sessionScopes.map((scope) => {
            const selected = scope.id === lockedScope.id;
            return (
              <DropdownMenuItem
                key={scope.id}
                onPointerEnter={() => onPreviewScope(scope.id)}
                onPointerLeave={() => onPreviewScope(null)}
                onFocus={() => onPreviewScope(scope.id)}
                onSelect={() => {
                  onLockScope(scope.id);
                  onPreviewScope(null);
                }}
                className="flex items-start gap-2 py-1.5"
              >
                <span className="mt-0.5 flex size-3.5 shrink-0 items-center justify-center">
                  {selected && <CheckIcon className="size-3.5 text-muted-foreground" />}
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block wrap-anywhere text-ui leading-4 text-foreground sm:truncate">
                    {scope.label}
                  </span>
                  {scope.summary && (
                    <span className="mt-0.5 block wrap-anywhere font-mono text-2xs leading-4 text-text-tertiary sm:truncate">
                      {scope.summary}
                    </span>
                  )}
                </span>
              </DropdownMenuItem>
            );
          })}
          {activePersistScopes.length > 0 && (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuLabel
                title={persistRule ?? undefined}
                className="wrap-anywhere px-2 py-1 font-normal text-2xs text-text-tertiary sm:truncate"
              >
                {t("req.always_allow_for", { rule: persistRule ?? "" })}
              </DropdownMenuLabel>
              {activePersistScopes.map((scope) => (
                <DropdownMenuItem
                  key={scope.id}
                  onPointerEnter={() => onPreviewScope(scope.id)}
                  onPointerLeave={() => onPreviewScope(null)}
                  onFocus={() => onPreviewScope(scope.id)}
                  onSelect={() => {
                    onPreviewScope(null);
                    onSubmit(scope.id);
                  }}
                  className="flex items-center justify-between gap-3 py-1.5 pl-7.5"
                >
                  <span className="min-w-0 truncate text-ui leading-4 text-foreground">
                    {scope.persist === "project" ? t("req.save_project") : t("req.save_global")}
                  </span>
                  <span className="shrink-0 font-mono text-2xs text-text-tertiary">
                    {scope.persist === "project" ? ".moc/config.toml" : "~/.moc/config.toml"}
                  </span>
                </DropdownMenuItem>
              ))}
            </>
          )}
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

export function PermissionCard({
  sessionId,
  request,
}: {
  sessionId: string;
  request: PermissionRequestParams;
}) {
  const t = useT();
  const cwd = useTranscript((state) => state.bySession[sessionId]?.info.cwd);
  const dangerous = request.dangerous === true;
  const details = request.details ?? undefined;
  const order = dangerous ? DANGEROUS_OPTION_ORDER : OPTION_ORDER;
  const options = useMemo(
    () => request.options.toSorted((a, b) => order[a.kind] - order[b.kind]),
    [request.options, order],
  );

  const scopedOption = useMemo(
    () => options.find((opt) => (opt.scopes?.length ?? 0) > 0),
    [options],
  );
  const scopes = scopedOption?.scopes ?? [];
  const sessionScopes = useMemo(() => scopes.filter((s) => !s.persist), [scopes]);
  const persistScopes = useMemo(() => scopes.filter((s) => Boolean(s.persist)), [scopes]);
  const defaultScopeId = sessionScopes[0]?.id ?? scopes[0]?.id ?? null;

  const [lockedScopeId, setLockedScopeId] = useState<string | null>(defaultScopeId);
  const [previewScopeId, setPreviewScopeId] = useState<string | null>(null);

  // 请求切换时重置锁定与预览档位到最窄安全默认项。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 按 request_id 精确重置交互状态
  useEffect(() => {
    setLockedScopeId(defaultScopeId);
    setPreviewScopeId(null);
  }, [request.request_id, defaultScopeId]);

  const lockedScope =
    sessionScopes.find((s) => s.id === lockedScopeId) ?? sessionScopes[0] ?? scopes[0];
  const previewScope = previewScopeId ? scopes.find((s) => s.id === previewScopeId) : undefined;
  const activeScope = previewScope ?? lockedScope;

  const heading = details?.heading || request.title || t("req.tool_perm");
  const category = details?.category || undefined;
  const summary = details?.summary || undefined;
  const note = details?.note || undefined;
  const command = details?.command || undefined;
  const paths = details?.paths?.length ? details.paths : undefined;
  const hasPathScopes = sessionScopes.some((scope) => scope.target === "path");
  const hasDiff = Boolean(request.diff && request.diff.files.length > 0);
  const toolLabel = request.tool_name ? toolDisplayName(request.tool_name) : "";
  const shell = !dangerous && Boolean(command);
  const meta = [toolLabel, shell ? undefined : details?.source].filter(Boolean).join(" · ");

  return (
    <section
      aria-label={heading}
      className={cn(
        "moc-fade-in space-y-2 border-l-2 pl-3.5",
        dangerous ? "border-destructive/50" : "border-border-strong",
      )}
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <ShieldAlertIcon
          className={cn(
            "size-3.5 shrink-0",
            dangerous ? "text-destructive" : "text-muted-foreground",
          )}
        />
        <span className="min-w-0 break-words text-sm font-medium text-foreground">{heading}</span>
        {category && (
          <span
            className={cn(
              "inline-flex items-center rounded-md px-1.5 py-0.5 text-2xs font-medium",
              dangerous ? "bg-destructive/10 text-destructive" : "bg-accent text-muted-foreground",
            )}
          >
            {category}
          </span>
        )}
        {toolLabel && (
          <span
            title={meta}
            className="ml-auto max-w-64 truncate font-mono text-2xs text-text-tertiary"
          >
            {toolLabel}
          </span>
        )}
      </div>

      {summary && (
        <p
          className={cn(
            "break-words text-ui leading-5",
            dangerous ? "text-foreground" : "text-muted-foreground",
          )}
        >
          {shell && <span className="font-medium">{t("req.model_reason")}: </span>}
          {summary}
        </p>
      )}
      {shell && details?.source && (
        <p className="text-xs text-muted-foreground">
          {t("req.previous_run")}: <code>{details.source}</code>
        </p>
      )}

      {command && (
        <PermissionCommand
          command={command}
          highlight={details?.highlight}
          scopes={sessionScopes}
          activeScope={activeScope}
          lockedScopeId={lockedScope?.id ?? null}
          dangerous={dangerous}
          onPreviewScope={setPreviewScopeId}
          onLockScope={setLockedScopeId}
        />
      )}

      {paths && (!hasDiff || hasPathScopes) && (
        <pre className="max-h-40 overflow-auto rounded-xl bg-code px-3 py-2 font-mono text-mono leading-5 whitespace-pre-wrap [overflow-wrap:anywhere] text-muted-foreground">
          {paths.map((pathText, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: 只读越界路径列表，行序即身份
            <Fragment key={index}>
              {index > 0 && "\n"}
              {index === 0 && hasPathScopes
                ? renderScopedText(pathText, {
                    baseOffset: 0,
                    target: "path",
                    scopes: sessionScopes,
                    activeScope,
                    lockedScopeId: lockedScope?.id ?? null,
                    dangerous,
                    onPreviewScope: setPreviewScopeId,
                    onLockScope: setLockedScopeId,
                  })
                : pathText}
            </Fragment>
          ))}
        </pre>
      )}

      {!details && request.body && (
        <pre className="max-h-56 overflow-auto rounded-xl bg-code px-3 py-2.5 font-mono text-mono leading-5 whitespace-pre-wrap [overflow-wrap:anywhere] text-muted-foreground">
          {request.body}
        </pre>
      )}

      {hasDiff && request.diff && (
        <div className="space-y-2">
          {request.diff.files.map((file) => (
            <DiffFile key={file.path} file={file} cwd={cwd} maxHeight={280} />
          ))}
        </div>
      )}

      {note && (
        <p className="break-words text-xs leading-5 text-text-tertiary">
          {shell && <span className="font-medium">{t("req.access_scope")}: </span>}
          {note}
        </p>
      )}

      <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
        {options.map((option) => {
          if (option === scopedOption && lockedScope && scopes.length > 1) {
            return (
              <ScopedSessionButton
                key={option.id}
                option={option}
                dangerous={dangerous}
                sessionScopes={sessionScopes}
                persistScopes={persistScopes}
                lockedScope={lockedScope}
                previewScope={previewScope}
                onPreviewScope={setPreviewScopeId}
                onLockScope={setLockedScopeId}
                onSubmit={(scopeId) => resolvePermission(sessionId, request.request_id, scopeId)}
              />
            );
          }
          const singleScope = option === scopedOption ? lockedScope : undefined;
          return (
            <button
              key={option.id}
              type="button"
              title={singleScope?.summary ?? undefined}
              className={cn(
                "inline-flex h-7 min-w-0 max-w-80 items-center justify-center rounded-md px-2.5 text-xs transition-colors outline-none",
                optionClass(option.kind, dangerous),
              )}
              onClick={() =>
                resolvePermission(sessionId, request.request_id, singleScope?.id ?? option.id)
              }
            >
              <span className="truncate">{singleScope?.label ?? option.label}</span>
            </button>
          );
        })}
      </div>
    </section>
  );
}
