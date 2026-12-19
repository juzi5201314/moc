// 实时成员状态栏：像素蜜蜂团队网格 + 选中成员详情卡。
// 按名册稳定排列，辅助角色（monitor）不混入业务团队网格与工作率分母；
// 统一四态色：进行中（brand 蓝）、已完工（success 绿）、中断/待输入（warn 橙）、空闲待命（中性灰）。

import { ArrowUpRightIcon, ChevronRightIcon } from "lucide-react";
import { useState } from "react";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { compactTokens, modelName } from "@/lib/models";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import { clearSubagentFocus } from "@/store/ui";
import { BeeSprite, BeeTile, memberBeePose } from "./bees";
import { type BoardProps, isAuxiliary } from "./data";
import { parseMemberReason } from "./overview-parts";
import { plainPreview } from "./post-body";
import { MemberStatus, memberState } from "./roster";

function activityOf(member: SwarmMember, cwd?: string): string {
  if (member.reason && member.reason !== "waiting_for_user") {
    return parseMemberReason(member.reason, cwd).headline;
  }
  return member.activity || plainPreview(member.brief, 240);
}

export function LiveHive({
  board,
  cwd,
  usage,
}: Pick<BoardProps, "board"> & { cwd?: string; usage: () => void }) {
  const t = useT();
  const [focus, setFocus] = useState("");
  const { phase, root_id } = board.summary;
  const sessionMembers = board.members.filter((m) => m.session_id && m.status !== "killed");
  const coreMembers = sessionMembers.filter((m) => !isAuxiliary(m.kind));
  const members = coreMembers.length > 0 ? coreMembers : sessionMembers;

  const selected =
    members.find((m) => m.name === focus) ??
    members.find((m) => m.status === "working" && !m.suspended) ??
    members.find((m) => m.suspended || m.reason === "waiting_for_user") ??
    members[0];

  if (!selected || phase === "off" || phase === "pending") return null;

  const workingCount = members.filter((m) => memberState(m) === "working").length;
  const doneCount = members.filter((m) => memberState(m) === "done").length;
  const queuedCount = members.filter((m) => memberState(m) === "queued").length;
  const interruptedCount = members.filter((m) => memberState(m) === "interrupted").length;

  const detail = activityOf(selected, cwd);
  const totalTokens = board.members.reduce((sum, m) => sum + m.tokens, 0);
  const selectedState = memberState(selected);
  const selectedWorking = selectedState === "working";
  const unreadActive = selected.unread > 0 && !selected.suspended && selected.status !== "stopped";

  const openSelected = () => {
    if (!selected.session_id) return;
    if (selected.kind) navigateToSubagent(root_id, selected.session_id);
    else clearSubagentFocus(root_id);
  };

  return (
    <section aria-label={t("sw.live")} className="flex min-w-0 flex-col gap-3">
      {/* 顶部实时汇总行：口径与下方业务团队网格一一对应 */}
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs tabular-nums text-muted-foreground">
        <h3 className="text-xs font-medium text-muted-foreground">{t("sw.team")}</h3>
        <span className="inline-flex items-center gap-1.5">
          <span
            aria-hidden="true"
            className={cn(
              "size-1.5 rounded-full",
              workingCount > 0 ? "bg-brand motion-safe:animate-pulse" : "bg-foreground/25",
            )}
          />
          {t("sw.working_count", { working: workingCount, members: members.length })}
        </span>
        {doneCount > 0 && (
          <span className="inline-flex items-center gap-1.5 text-success">
            <span aria-hidden="true" className="size-1.5 rounded-full bg-success" />
            {t("sw.done_count", { n: doneCount })}
          </span>
        )}
        {queuedCount > 0 && (
          <span>
            {queuedCount} {t("sw.queued")}
          </span>
        )}
        {interruptedCount > 0 && (
          <span className="font-medium text-warn">
            {t("sw.interruptions", { n: interruptedCount })}
          </span>
        )}
        <Button
          size="xs"
          variant="ghost"
          className="ml-auto gap-0.5 font-mono text-xs tabular-nums text-muted-foreground hover:text-foreground"
          title={`${totalTokens.toLocaleString()} tokens`}
          onClick={usage}
        >
          <span>{compactTokens(totalTokens) || "0"} tokens</span>
          <ChevronRightIcon className="size-3.5" />
        </Button>
      </div>

      {/* 成员像素蜂响应式网格：自适应列宽，减少长名截断与行尾落单 */}
      <fieldset
        className="m-0 grid grid-cols-[repeat(auto-fill,minmax(88px,1fr))] gap-2 border-0 p-0"
        aria-label={t("sw.team")}
      >
        {members.map((m) => {
          const state = memberState(m);
          const alert = state === "interrupted" || state === "user";
          const active = state === "working";
          const done = state === "done";
          const label = t(`sw.${state}`);
          const isSelected = selected === m;
          const displayName = m.kind ? m.name : t("sw.coordinator");
          return (
            <button
              key={m.name}
              type="button"
              aria-label={`@${m.name} · ${label}`}
              aria-pressed={isSelected}
              title={`@${m.name} · ${label} · ${m.model}`}
              onClick={() => setFocus(m.name)}
              className="group/bee flex min-w-0 flex-col items-center gap-1 rounded-lg py-0.5 text-center transition-opacity"
            >
              <BeeTile
                name={m.name}
                pose={memberBeePose(m)}
                size="sm"
                selected={isSelected}
                statusDot={alert ? "warn" : active ? "working" : done ? "done" : null}
              />
              <span
                className={cn(
                  "w-full truncate px-0.5 text-2xs transition-colors",
                  isSelected
                    ? "font-medium text-foreground"
                    : "text-muted-foreground group-hover/bee:text-foreground",
                )}
              >
                {displayName}
              </span>
            </button>
          );
        })}
      </fieldset>

      {/* 选中成员详情卡：头部单行不折行，长报错仅显单行摘要（完整诊断在顶部 Attention 展开） */}
      <div className="flex min-w-0 flex-col gap-2 rounded-xl bg-code p-3.5 ring-1 ring-inset ring-border-subtle">
        <div className="flex min-w-0 items-center gap-2">
          <BeeSprite name={selected.name} pose={memberBeePose(selected)} size="xs" />
          <strong className="shrink-0 text-ui font-semibold text-foreground">
            @{selected.name}
          </strong>
          <MemberStatus member={selected} />
          <span
            className="hidden min-w-0 flex-1 truncate font-mono text-2xs text-text-tertiary @min-[30rem]/swarm:inline"
            title={selected.model}
          >
            {modelName(selected.model)}
          </span>
          {selected.session_id && (
            <Button
              size="xs"
              variant="secondary"
              className="ml-auto shrink-0"
              onClick={openSelected}
            >
              <span>{t(selected.kind ? "sw.enter" : "sw.back")}</span>
              <ArrowUpRightIcon data-icon="inline-end" />
            </Button>
          )}
        </div>

        {detail &&
          (selectedWorking ? (
            <div title={detail} className="truncate text-xs">
              <Shimmer as="span">{detail}</Shimmer>
            </div>
          ) : (
            <p
              title={detail}
              className={cn(
                "line-clamp-2 text-xs leading-relaxed [overflow-wrap:anywhere]",
                selected.suspended ? "text-warn" : "text-muted-foreground",
              )}
            >
              {detail}
            </p>
          ))}

        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-2xs tabular-nums text-text-tertiary">
          <span className="@min-[30rem]/swarm:hidden" title={selected.model}>
            {modelName(selected.model)}
          </span>
          <span>{t("sw.calls", { n: selected.steps })}</span>
          <span title={`${selected.tokens.toLocaleString()} tokens`}>
            {compactTokens(selected.tokens) || "0"} tokens
          </span>
          <span>
            {selected.posts} {t("sw.posts")}
          </span>
          <span className={cn(unreadActive && "font-medium text-brand")}>
            {t("sw.unread")} {selected.unread}
          </span>
        </div>
      </div>
    </section>
  );
}
