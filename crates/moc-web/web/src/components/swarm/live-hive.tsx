// 蜂房固定按名册排列，不随状态重新排序；只有真实在途的成员显示动效。
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import type { BoardProps } from "./data";
import { MemberStatus, memberState } from "./roster";

/** 相邻两排错开半格；末排居中，房间窄时随容器缩放。 */
function cell(index: number, count: number, columns: number) {
  const pair = 2 * columns - 1;
  const offset = index % pair;
  const second = offset >= columns;
  const i = second ? offset - columns : offset;
  const width = Math.min(columns - Number(second), count - index + i);
  return {
    gridRow: Math.floor(index / pair) * 2 + Number(second) + 1,
    gridColumn: `${columns - width + i * 2 + 1} / span 2`,
    marginBottom: index - i + width < count ? "-20%" : 0,
    clipPath: "polygon(50% 0,100% 25%,100% 75%,50% 100%,0 75%,0 25%)",
  };
}

function activity(member: SwarmMember) {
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
  const detail = activity(selected);
  const count = members.length;
  const columns = Math.min(5, Math.ceil(Math.sqrt(count * 1.5)));
  const tokens = board.members.reduce((sum, m) => sum + m.tokens, 0);
  return (
    <section aria-label={t("sw.live")} className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs tabular-nums text-muted-foreground">
        <h3 className="text-ui font-medium text-foreground">{t("sw.live")}</h3>
        {pulse && (
          <span>{t("sw.working_count", { working: pulse.working, members: pulse.members })}</span>
        )}
        {!!pulse?.queued && (
          <span>
            {pulse.queued} {t("sw.queued")}
          </span>
        )}
        {!!pulse?.interrupted && (
          <span className="text-warn">{t("sw.interruptions", { n: pulse.interrupted })}</span>
        )}
        <Button size="xs" variant="ghost" className="ml-auto" onClick={usage}>
          {tokens.toLocaleString()} tokens ›
        </Button>
      </div>
      {count > 1 && (
        <div
          className="grid justify-center gap-1 py-1"
          style={{ gridTemplateColumns: `repeat(${columns * 2},minmax(0,2.8rem))` }}
        >
          {members.map((m, index) => {
            const state = memberState(m);
            const alert = state === "interrupted" || state === "user";
            const active = state === "working";
            const label = t(`sw.${state}`);
            return (
              <button
                key={m.name}
                type="button"
                aria-label={`@${m.name} · ${label}`}
                aria-pressed={selected === m}
                title={`@${m.name} · ${label} · ${m.model}`}
                onClick={() => setFocus(m.name)}
                className={cn(
                  "relative flex aspect-[0.9] min-w-0 flex-col items-center justify-center gap-0.5 bg-code px-1 text-muted-foreground outline-none motion-safe:transition-colors hover:bg-accent focus-visible:underline",
                  active && "bg-brand/10 text-brand",
                  alert && "bg-warn/10 text-warn",
                  selected === m && "bg-accent text-foreground",
                  selected === m && active && "bg-brand/15 text-brand",
                  selected === m && alert && "bg-warn/15 text-warn",
                )}
                style={cell(index, count, columns)}
              >
                <span className="w-full truncate text-xs font-medium">
                  {m.kind ? m.name : t("sw.coordinator")}
                </span>
                <span className="w-full truncate text-2xs">{label}</span>
                {active && (
                  <span
                    aria-hidden
                    className="absolute top-[17%] h-0.5 w-1/4 rounded-full bg-current motion-safe:animate-pulse"
                  />
                )}
                {selected === m && (
                  <span
                    aria-hidden
                    className="absolute bottom-[17%] size-1 rounded-full bg-current"
                  />
                )}
              </button>
            );
          })}
        </div>
      )}
      <div className="flex flex-col gap-1.5 rounded-xl bg-code p-3 text-xs text-muted-foreground">
        <div className="flex flex-wrap items-center gap-2">
          <strong className="font-medium text-foreground">@{selected.name}</strong>
          <MemberStatus member={selected} />
          <span className="min-w-0 truncate" title={selected.model}>
            {selected.model}
          </span>
          {selected.kind && selected.session_id && (
            <Button
              size="xs"
              variant="secondary"
              className="ml-auto"
              onClick={() =>
                selected.session_id && navigateToSubagent(root_id, selected.session_id)
              }
            >
              {t("sw.enter")} ↗
            </Button>
          )}
        </div>
        {detail && (
          <p
            title={detail}
            className={cn(
              "line-clamp-2 [overflow-wrap:anywhere]",
              selected.suspended && "text-warn",
            )}
          >
            {detail}
          </p>
        )}
        <p className="tabular-nums text-text-tertiary">
          {t("sw.calls", { n: selected.steps })} · {selected.tokens.toLocaleString()} tokens ·{" "}
          {selected.posts} {t("sw.posts")} · {t("sw.unread")} {selected.unread}
        </p>
      </div>
      {board.recent?.map((item) => (
        <button
          key={item.seq}
          type="button"
          onClick={() => jump(item.seq)}
          className="flex gap-2 text-left text-xs text-muted-foreground hover:text-foreground"
        >
          <span className="font-mono text-brand">#{item.seq}</span>
          <span className="min-w-0 truncate">{item.text}</span>
        </button>
      ))}
    </section>
  );
}
