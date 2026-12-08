// core 发来的工具授权反向请求，以极简流式块停在对话流末尾，处理完即消失。
// 遵循 DESIGN.md：去卡片外框、2px 左线标示挂起态、严格左缘对齐、无描边 bg-code 代码卡。

import { ShieldAlertIcon } from "lucide-react";
import { Fragment, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { CopyButton } from "@/components/chat/tool-views";
import { DiffFile } from "@/components/panels/diff-file";
import { useT } from "@/lib/i18n";
import { toolDisplayName } from "@/lib/tool-view";
import { cn } from "@/lib/utils";
import type { PermissionOption, PermissionRequestParams } from "@/protocol/types";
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

/**
 * 将单行由顶层 `&&` 连接的复合命令拆成逻辑步骤便于审阅；
 * 跳过引号、转义与括号嵌套内的 `&&`，已含换行或无法拆成多段时返回 null。
 */
export function splitShellChain(command: string): string[] | null {
  if (command.includes("\n")) return null;
  const parts: string[] = [];
  let quote: "'" | '"' | null = null;
  let parenDepth = 0;
  let braceDepth = 0;
  let start = 0;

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
      const seg = command.slice(start, i).trim();
      if (!seg) return null;
      parts.push(seg);
      start = i + 2;
      i++;
    }
  }

  if (parts.length === 0) return null;
  const tail = command.slice(start).trim();
  if (!tail) return null;
  parts.push(tail);
  return parts;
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

function PermissionCommand({ command, highlight }: { command: string; highlight?: string | null }) {
  const t = useT();
  const [raw, setRaw] = useState(false);
  const preRef = useRef<HTMLPreElement>(null);
  const steps = useMemo(() => {
    const parts = splitShellChain(command);
    if (!parts) return null;
    // 命中片段本身跨过 `&&` 时保持原文，避免丢高亮。
    if (highlight && command.includes(highlight) && !parts.some((p) => p.includes(highlight))) {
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
                {renderHighlighted(step, highlight)}
              </Fragment>
            ))
          : renderHighlighted(command, highlight)}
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
  const options = request.options.toSorted((a, b) => order[a.kind] - order[b.kind]);

  const heading = details?.heading || request.title || t("req.tool_perm");
  const category = details?.category || undefined;
  const summary = details?.summary || undefined;
  const note = details?.note || undefined;
  const command = details?.command || undefined;
  const paths = details?.paths?.length ? details.paths : undefined;
  const hasDiff = Boolean(request.diff && request.diff.files.length > 0);
  const toolLabel = request.tool_name ? toolDisplayName(request.tool_name) : "";
  const meta = [toolLabel, details?.source].filter(Boolean).join(" · ");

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
          {summary}
        </p>
      )}

      {command && <PermissionCommand command={command} highlight={details?.highlight} />}

      {paths && !hasDiff && (
        <pre className="max-h-40 overflow-auto rounded-xl bg-code px-3 py-2 font-mono text-mono leading-5 whitespace-pre-wrap [overflow-wrap:anywhere] text-muted-foreground">
          {paths.join("\n")}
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

      {note && <p className="break-words text-xs leading-5 text-text-tertiary">{note}</p>}

      <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
        {options.map((option) => (
          <button
            key={option.id}
            type="button"
            className={cn(
              "inline-flex h-7 items-center justify-center rounded-md px-2.5 text-xs transition-colors outline-none",
              optionClass(option.kind, dangerous),
            )}
            onClick={() => resolvePermission(sessionId, request.request_id, option.id)}
          >
            {option.label}
          </button>
        ))}
      </div>
    </section>
  );
}
