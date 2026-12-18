// 实时成员状态栏：像素蜜蜂团队筛选条 + 选中成员详情卡 + 最近帖子快捷跳转。
// 按名册稳定排列，不随状态重排；仅真实在途或等待中断的成员显示振翅与状态点。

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
import type { BoardProps } from "./data";
import { CitedText } from "./post-body";
import { MemberStatus, memberState } from "./roster";

function activityOf(member: SwarmMember): string {
  return member.reason && member.reason !== "waiting_for_user"
    ? member.reason
    : member.activity || member.brief;
}

export function LiveHive({
  board,
  jump,
  usage,
}: Pick<BoardProps, "board" | "jump"> & { usage: () => void }) {
  const t = useT();
  const [focus, setFocus] = useState("");
  const { pulse, phase, root_id } = board.summary;
  const members = board.members.filter((m) => m.session_id && m.status !== "killed");
  const selected =
    members.find((m) => m.name === focus) ??
    members.find((m) => m.suspended || m.reason === "waiting_for_user") ??
    members.find((m) => m.status === "working") ??
    members[0];

  if (!selected || phase === "off" || phase === "pending") return null;

  const detail = activityOf(selected);
  const totalTokens = board.members.reduce((sum, m) => sum + m.tokens, 0);
  const selectedWorking = selected.status === "working" && !selected.suspended;

  const openSelected = () => {
    if (!selected.session_id) return;
    if (selected.kind) navigateToSubagent(root_id, selected.session_id);
    else clearSubagentFocus(root_id);
  };

  return (
    <section aria-label={t("sw.live")} className="flex min-w-0 flex-col gap-3">
      {/* 顶部实时汇总行 */}
      <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-xs tabular-nums text-muted-foreground">
        <h3 className="text-xs font-medium text-muted-foreground">{t("sw.team")}</h3>
        {pulse && (
          <span className="inline-flex items-center gap-1.5">
            <span
              aria-hidden="true"
              className={cn(
                "size-1.5 rounded-full",
                pulse.working > 0 ? "bg-brand motion-safe:animate-pulse" : "bg-foreground/25",
              )}
            />
            {t("sw.working_count", { working: pulse.working, members: pulse.members })}
          </span>
        )}
        {!!pulse?.queued && (
          <span>
            {pulse.queued} {t("sw.queued")}
          </span>
        )}
        {!!pulse?.interrupted && (
          <span className="font-medium text-warn">
            {t("sw.interruptions", { n: pulse.interrupted })}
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

      {/* 成员像素蜂网格：2 人整洁左排，16 人自动折行，绝不裁字 */}
      <fieldset className="m-0 flex flex-wrap gap-2 border-0 p-0" aria-label={t("sw.team")}>
        {members.map((m) => {
          const state = memberState(m);
          const alert = state === "interrupted" || state === "user";
          const active = state === "working";
          const label = t(`sw.${state}`);
          const isSelected = selected === m;
          return (
            <button
              key={m.name}
              type="button"
              aria-label={`@${m.name} · ${label}`}
              aria-pressed={isSelected}
              title={`@${m.name} · ${label} · ${m.model}`}
              onClick={() => setFocus(m.name)}
              className="group/bee flex w-[72px] flex-col items-center gap-1 rounded-lg py-0.5 text-center transition-opacity"
            >
              <BeeTile
                name={m.name}
                pose={memberBeePose(m)}
                size="sm"
                selected={isSelected}
                statusDot={alert ? "warn" : active ? "working" : null}
              />
              <span
                className={cn(
                  "w-full truncate text-2xs transition-colors",
                  isSelected
                    ? "font-medium text-foreground"
                    : "text-muted-foreground group-hover/bee:text-foreground",
                )}
              >
                {m.kind ? m.name : t("sw.coordinator")}
              </span>
            </button>
          );
        })}
      </fieldset>

      {/* 选中成员详情卡 */}
      <div className="flex min-w-0 flex-col gap-2 rounded-xl bg-code p-3.5 ring-1 ring-inset ring-border-subtle">
        <div className="flex flex-wrap items-center gap-2">
          <BeeSprite name={selected.name} pose={memberBeePose(selected)} size="xs" />
          <strong className="text-ui font-semibold text-foreground">@{selected.name}</strong>
          <MemberStatus member={selected} />
          <span
            className="min-w-0 truncate font-mono text-2xs text-text-tertiary"
            title={selected.model}
          >
            {modelName(selected.model)}
          </span>
          {selected.session_id && (
            <Button size="xs" variant="secondary" className="ml-auto" onClick={openSelected}>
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
          <span>{t("sw.calls", { n: selected.steps })}</span>
          <span title={`${selected.tokens.toLocaleString()} tokens`}>
            {compactTokens(selected.tokens) || "0"} tokens
          </span>
          <span>
            {selected.posts} {t("sw.posts")}
          </span>
          <span className={cn(selected.unread > 0 && "font-medium text-brand")}>
            {t("sw.unread")} {selected.unread}
          </span>
        </div>
      </div>

      {/* 最近消息快捷跳转：固定 #seq 宽度不折行 */}
      {board.recent && board.recent.length > 0 && (
        <div className="flex flex-col gap-1.5">
          <span className="text-xs font-medium text-muted-foreground">{t("sw.recent")}</span>
          <div className="divide-y divide-border-subtle rounded-xl bg-card ring-1 ring-inset ring-border-subtle">
            {board.recent.map((item) => (
              <button
                key={item.seq}
                type="button"
                onClick={() => jump(item.seq)}
                className="flex w-full min-w-0 items-baseline gap-2.5 px-3 py-2 text-left text-xs transition-colors first:rounded-t-xl last:rounded-b-xl hover:bg-surface-hover"
              >
                <span className="shrink-0 whitespace-nowrap font-mono font-medium text-brand">
                  #{item.seq}
                </span>
                <span className="min-w-0 flex-1 truncate text-muted-foreground">
                  <CitedText text={item.text} />
                </span>
              </button>
            ))}
          </div>
        </div>
      )}
    </section>
  );
}
