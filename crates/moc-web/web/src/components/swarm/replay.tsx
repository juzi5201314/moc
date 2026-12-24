// 图谱只建一次有序事件索引；拖动和播放仅按当前水位查询成员和边，不重扫对话。
// 提供两种视图：Hive（SVG 六边形组蜂房 + 矢量蜜蜂落位与消息光束）与 Mentions（胶囊节点曲线点名图 + 节点聚焦）。

import {
  ArrowRightIcon,
  ArrowUpRightIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  DownloadIcon,
  PauseIcon,
  PlayIcon,
  SkipBackIcon,
  XIcon,
} from "lucide-react";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { HeaderTooltip } from "@/components/chat/session-header";
import { IconButton } from "@/components/common/icon-button";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { useT } from "@/lib/i18n";
import { modelName } from "@/lib/models";
import { cn } from "@/lib/utils";
import type { SwarmBoard, SwarmMember, SwarmMessage, SwarmReplay } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import { BeeSprite, beeDataUrl, memberBeePose } from "./bees";
import { errorText, isAuxiliary, queryBoard, useHistory } from "./data";
import { parseMemberReason } from "./overview-parts";
import {
  BriefPostContent,
  PostMarkdown,
  parseBriefPost,
  plainPreview,
  shortClock,
  stripLeadingMentions,
} from "./post-body";
import { MemberStatus, memberState } from "./roster";

export function countAt(events: number[], seq: number) {
  let low = 0;
  let high = events.length;
  while (low < high) {
    const mid = low + Math.floor((high - low) / 2);
    if (events[mid] <= seq) low = mid + 1;
    else high = mid;
  }
  return low;
}

export function buildIndex(posts: SwarmMessage[], broadcast: boolean) {
  const activity = new Map<string, number[]>();
  const edges = new Map<
    string,
    { from: string; to: string; events: number[]; direct: number[]; viaAll: number[] }
  >();
  const broadcasts = new Map<string, number[]>();
  const unaddressed = new Map<string, number[]>();

  for (const p of posts) {
    if (p.control) continue;
    const times = activity.get(p.author) ?? [];
    times.push(p.seq);
    activity.set(p.author, times);

    if (p.broadcast) {
      const b = broadcasts.get(p.author) ?? [];
      b.push(p.seq);
      broadcasts.set(p.author, b);
    }

    const validRecipients = p.recipients.filter((n) => n !== p.author);
    if (!validRecipients.length && !p.broadcast) {
      const u = unaddressed.get(p.author) ?? [];
      u.push(p.seq);
      unaddressed.set(p.author, u);
    }

    if (p.broadcast && !broadcast) continue;
    for (const name of p.recipients) {
      const key = `${p.author}:${name}`;
      const edge = edges.get(key) ?? {
        from: p.author,
        to: name,
        events: [],
        direct: [],
        viaAll: [],
      };
      edge.events.push(p.seq);
      if (p.broadcast) edge.viaAll.push(p.seq);
      else edge.direct.push(p.seq);
      edges.set(key, edge);
    }
  }
  return { activity, edges: Array.from(edges.values()), broadcasts, unaddressed };
}

// ---------- Hive 六边形蜂巢地图 ----------

const HEX_RING: readonly [number, number][] = [
  [0, -1],
  [1, -1],
  [1, 0],
  [0, 1],
  [-1, 1],
  [-1, 0],
];
const HEX_FEW: Record<number, readonly number[]> = {
  1: [0],
  2: [5, 1],
  3: [0, 2, 4],
  4: [5, 1, 4, 2],
  5: [5, 0, 1, 4, 2],
};
const HEX_DIRS: readonly [number, number][] = [
  [1, 0],
  [0, 1],
  [-1, 1],
  [-1, 0],
  [0, -1],
  [1, -1],
];

function hexSlots(count: number): [number, number][] {
  if (count < 1) return [];
  if (count < 6) return HEX_FEW[count].map((k) => HEX_RING[k]);
  const out: [number, number][] = [];
  for (let ring = 1; out.length < count; ring++) {
    let q = 0;
    let r = -ring;
    for (const [dq, dr] of HEX_DIRS) {
      for (let j = 0; j < ring; j++) {
        out.push([q, r]);
        q += dq;
        r += dr;
      }
    }
  }
  return out.slice(0, count);
}

function hexPath(x: number, y: number, r: number, startDeg = 0): string {
  let d = "";
  for (let k = 0; k < 6; k++) {
    const a = ((startDeg + 60 * k) * Math.PI) / 180;
    d += `${k ? "L" : "M"}${(x + r * Math.cos(a)).toFixed(1)} ${(y + r * Math.sin(a)).toFixed(1)}`;
  }
  return `${d}Z`;
}

function clipLabel(text: string, max: number): string {
  return text.length > max ? `${text.slice(0, Math.max(1, max - 1))}…` : text;
}

function HiveMap({
  board,
  current,
  activity,
  seq,
  hideIdle,
  width,
}: {
  board: SwarmBoard;
  current?: SwarmMessage;
  activity: Map<string, number[]>;
  seq: number;
  hideIdle: boolean;
  width: number;
}) {
  const t = useT();
  const [selectedGroup, setSelectedGroup] = useState<string | null>(null);

  const coordinator = board.members.find((m) => !m.kind) ?? board.members[0];
  const workers = board.members
    .filter((m) => Boolean(m.kind) && !isAuxiliary(m.kind))
    .filter(
      (m) => !hideIdle || m.status === "working" || countAt(activity.get(m.name) ?? [], seq) > 0,
    );

  const cells = useMemo(() => {
    const grouped = new Map<string, SwarmMember[]>();
    for (const m of workers) {
      const key = m.group || t("sw.group");
      const list = grouped.get(key) ?? [];
      list.push(m);
      grouped.set(key, list);
    }
    return Array.from(grouped, ([title, members]) => {
      const working = members.filter((m) => m.status === "working" && !m.suspended).length;
      const warn = members.filter((m) => m.suspended || m.reason === "waiting_for_user").length;
      const live = members.filter((m) => m.status !== "killed").length;
      return { id: title, title, members, working, warn, live };
    });
  }, [workers, t]);

  const activeCell = cells.find((c) => c.id === selectedGroup) ?? null;

  const K = Math.sqrt(3) / 2;
  const slots = hexSlots(cells.length);
  const ux = (q: number) => 1.5 * q;
  const uy = (q: number, r: number) => 2 * K * (r + q / 2);
  const xs = [0, ...slots.map(([q]) => ux(q))];
  const ys = [0, ...slots.map(([q, r]) => uy(q, r))];
  const spanX = Math.max(...xs) - Math.min(...xs) + 2;
  const spanY = Math.max(...ys) - Math.min(...ys) + 2 * K;

  const usableW = Math.max(320, width - 16);
  const fit = usableW / spanX;
  const gap = fit < 52 ? 4 : 8;
  const R = Math.max(46, Math.min(88, fit - gap / 2));
  const G = R + gap / 2;
  const compact = R < 68;
  const stageW = Math.max(usableW, Math.ceil(spanX * G + 16));
  const stageH = Math.ceil(spanY * G + 16);
  const ox = stageW / 2 - ((Math.max(...xs) + Math.min(...xs)) / 2) * G;
  const oy = 8 + K * R - Math.min(...ys) * G;

  const beePos = new Map<string, { x: number; y: number; member: SwarmMember; queen?: boolean }>();
  if (coordinator) {
    beePos.set(coordinator.name, {
      x: ox,
      y: oy - (compact ? 6 : 12),
      member: coordinator,
      queen: true,
    });
  }

  const placedCells = cells.map((cell, idx) => {
    const [q, r] = slots[idx];
    const x = ox + ux(q) * G;
    const y = oy + uy(q, r) * G;
    const ranked = [...cell.members].sort((a, b) => {
      const rank = (m: SwarmMember) =>
        m.suspended ? 0 : m.status === "working" ? 1 : m.status === "killed" ? 3 : 2;
      return rank(a) - rank(b);
    });
    const cap = compact ? 3 : 4;
    const shown = ranked.slice(0, cap);
    const extra = Math.max(0, ranked.length - shown.length);
    const per = compact ? shown.length : Math.min(2, shown.length);
    const rows = !compact && shown.length > 2 ? [shown.slice(0, per), shown.slice(per)] : [shown];
    const stepX = compact ? 24 : 42;
    const stepY = 30;
    const baseY = y + (compact ? R * 0.28 : rows.length > 1 ? 4 : 14);

    rows.forEach((row, ri) => {
      row.forEach((member, ci) => {
        beePos.set(member.name, {
          x: x + (ci - (row.length - 1) / 2) * stepX,
          y: baseY + ri * stepY,
          member,
        });
      });
    });

    return { ...cell, x, y, extra };
  });

  // 构造当前发言光束与中断等待虚线
  const beams: { id: string; d: string; endX: number; endY: number; warn: boolean }[] = [];
  const pushCurve = (fromName: string, toName: string, warn: boolean) => {
    const a = beePos.get(fromName);
    const b = beePos.get(toName);
    if (!a || !b || fromName === toName) return;
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const len = Math.hypot(dx, dy) || 1;
    const padA = a.queen ? 36 : 26;
    const padB = b.queen ? 36 : 26;
    if (len < padA + padB + 8) return;
    const vx = dx / len;
    const vy = dy / len;
    const x1 = a.x + vx * padA;
    const y1 = a.y + vy * padA;
    const x2 = b.x - vx * padB;
    const y2 = b.y - vy * padB;
    const bend = Math.min(24, (len - padA - padB) * 0.18);
    const mx = (x1 + x2) / 2 - vy * bend;
    const my = (y1 + y2) / 2 + vx * bend;
    beams.push({
      id: `${warn ? "w" : "b"}:${fromName}:${toName}`,
      d: `M${x1.toFixed(1)} ${y1.toFixed(1)} Q${mx.toFixed(1)} ${my.toFixed(1)} ${x2.toFixed(1)} ${y2.toFixed(1)}`,
      endX: x2,
      endY: y2,
      warn,
    });
  };

  if (coordinator) {
    for (const m of workers) {
      if (m.suspended && m.status !== "killed") {
        pushCurve(m.name, coordinator.name, true);
      }
    }
  }
  if (current && !current.control) {
    for (const recipient of current.recipients) {
      pushCurve(current.author, recipient, false);
    }
  }

  const workingTotal = board.members.filter((m) => m.status === "working" && !m.suspended).length;
  const liveTotal = board.members.filter((m) => m.status !== "killed").length;

  return (
    <div className="flex flex-col gap-3">
      <div className="overflow-x-auto rounded-xl bg-code p-2">
        <div className="relative mx-auto" style={{ width: stageW, height: stageH }}>
          <svg
            role="img"
            aria-label={t("sw.live")}
            viewBox={`0 0 ${stageW} ${stageH}`}
            width={stageW}
            height={stageH}
            className="block overflow-visible select-none"
          >
            <title>{t("sw.live")}</title>
            {/* 中心协调者蜂房 */}
            <path
              d={hexPath(ox, oy, R)}
              fill="var(--background)"
              stroke="var(--border)"
              strokeWidth={1.2}
            />
            <text
              x={ox}
              y={oy + (compact ? R * 0.48 : R * 0.42)}
              textAnchor="middle"
              fontSize={12}
              fontWeight={600}
              fill="var(--foreground)"
            >
              {t("sw.coordinator")}
            </text>
            {!compact && (
              <text
                x={ox}
                y={oy + R * 0.42 + 15}
                textAnchor="middle"
                fontSize={11}
                fill="var(--muted-foreground)"
              >
                {workingTotal > 0
                  ? t("sw.working_count", { working: workingTotal, members: liveTotal })
                  : t("sw.waiting")}
              </text>
            )}

            {/* 各分组蜂房 */}
            {placedCells.map((cell) => {
              const isSel = activeCell?.id === cell.id;
              const stroke = cell.warn > 0 ? "var(--warn)" : "var(--border)";
              const activeRatio = cell.live > 0 ? cell.working / cell.live : 0;
              return (
                // biome-ignore lint/a11y/useSemanticElements: SVG g 无法改写为 HTML button
                <g
                  key={cell.id}
                  role="button"
                  tabIndex={0}
                  aria-label={cell.title}
                  aria-pressed={isSel}
                  className="cursor-pointer"
                  onClick={() => setSelectedGroup(isSel ? null : cell.id)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      setSelectedGroup(isSel ? null : cell.id);
                    }
                  }}
                >
                  <title>
                    {cell.title} · {cell.live} {t("sw.progress")}
                  </title>
                  <path
                    d={hexPath(cell.x, cell.y, R)}
                    fill={
                      isSel
                        ? "color-mix(in srgb, var(--brand) 9%, var(--background))"
                        : "var(--background)"
                    }
                    stroke={stroke}
                    strokeWidth={1.2}
                    className="transition-colors"
                  />
                  {activeRatio > 0 && (
                    <path
                      d={hexPath(cell.x, cell.y, R - 2, -120)}
                      fill="none"
                      stroke="var(--brand)"
                      strokeWidth={2.2}
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      pathLength={1}
                      strokeDasharray={`${Math.min(1, activeRatio).toFixed(3)} 1`}
                      pointerEvents="none"
                    />
                  )}
                  {isSel && (
                    <path
                      d={hexPath(cell.x, cell.y, R + 1.5)}
                      fill="none"
                      stroke="var(--brand)"
                      strokeWidth={2}
                      strokeLinejoin="round"
                      pointerEvents="none"
                    />
                  )}
                  <text
                    x={cell.x}
                    y={cell.y - K * R + (compact ? 18 : 24)}
                    textAnchor="middle"
                    fontSize={compact ? 11 : 12}
                    fontWeight={600}
                    fill="var(--foreground)"
                  >
                    {clipLabel(cell.title, compact ? 8 : 12)}
                  </text>
                  <text
                    x={cell.x}
                    y={cell.y - K * R + (compact ? 31 : 39)}
                    textAnchor="middle"
                    fontSize={11}
                    fill={cell.warn > 0 ? "var(--warn)" : "var(--muted-foreground)"}
                  >
                    {cell.warn > 0
                      ? `${cell.warn} ! · ${cell.live}`
                      : `${cell.working}/${cell.live}`}
                    {cell.extra > 0 ? ` (+${cell.extra})` : ""}
                  </text>
                </g>
              );
            })}

            {/* 消息光束与等待虚线 */}
            {beams.map((beam) => (
              <g key={beam.id} pointerEvents="none">
                <path
                  d={beam.d}
                  fill="none"
                  stroke={beam.warn ? "var(--warn)" : "var(--brand)"}
                  strokeWidth={1.6}
                  strokeLinecap="round"
                  opacity={0.7}
                  className={beam.warn ? "moc-hive-wait-line" : undefined}
                />
                {!beam.warn && (
                  <circle cx={beam.endX} cy={beam.endY} r={3} fill="var(--brand)" opacity={0.95} />
                )}
              </g>
            ))}
          </svg>

          {/* 矢量蜜蜂精灵叠加层（随坐标平滑飞移） */}
          {Array.from(beePos, ([name, pos]) => {
            const st = memberState(pos.member);
            const spriteSize = pos.queen ? (compact ? "sm" : "lg") : compact ? "xs" : "md";
            const dims =
              spriteSize === "lg"
                ? { w: 46, h: 40 }
                : spriteSize === "sm"
                  ? { w: 24, h: 21 }
                  : spriteSize === "xs"
                    ? { w: 18, h: 15 }
                    : { w: 30, h: 26 };
            const isWarn = st === "interrupted" || st === "user";
            const isWorking = st === "working";
            const groupKey = pos.member.group || t("sw.group");
            return (
              <button
                key={name}
                type="button"
                title={`@${name} · ${t(`sw.${st}`)} · ${pos.member.model}`}
                onClick={() => {
                  if (pos.member.kind) {
                    setSelectedGroup((prev) => (prev === groupKey ? null : groupKey));
                  }
                }}
                className={cn(
                  "absolute top-0 left-0 cursor-pointer rounded-md transition-transform duration-500 ease-[var(--ease-out-expo)]",
                  pos.member.status === "killed" && "opacity-35 grayscale",
                )}
                style={{
                  transform: `translate(${(pos.x - dims.w / 2).toFixed(1)}px, ${(pos.y - dims.h / 2).toFixed(1)}px)`,
                }}
              >
                <BeeSprite
                  name={name}
                  pose={memberBeePose(pos.member)}
                  size={spriteSize}
                  bob={isWorking}
                  className={cn(isWarn && "-rotate-12")}
                />
                {isWarn && (
                  <span
                    aria-hidden="true"
                    className="absolute -top-0.5 -right-0.5 size-2 rounded-full bg-warn ring-2 ring-code"
                  />
                )}
              </button>
            );
          })}
        </div>
      </div>

      {/* 极简图例 */}
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-2xs text-text-tertiary">
        <span className="inline-flex items-center gap-1.5">
          <span className="h-0.5 w-4 rounded-full bg-brand" />
          {t("sw.hive_legend_beam")}
        </span>
        <span className="inline-flex items-center gap-1.5">
          <span className="w-4 border-t border-dashed border-warn" />
          {t("sw.hive_legend_wait")}
        </span>
        {cells.length > 0 && <span>{t("sw.hive_legend_cell")}</span>}
      </div>

      {/* 选中蜂房分组成员详情卡 */}
      {activeCell && (
        <div className="flex flex-col gap-2 rounded-xl bg-code p-3.5">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-baseline gap-2">
              <strong className="text-sm font-semibold text-foreground">{activeCell.title}</strong>
              <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                {activeCell.working}/{activeCell.live}
              </span>
            </div>
            <IconButton size="xs" label={t("sw.close")} onClick={() => setSelectedGroup(null)}>
              <XIcon />
            </IconButton>
          </div>
          <div className="flex flex-col gap-1">
            {activeCell.members.map((m) => (
              <div
                key={m.name}
                className="flex items-center gap-2.5 rounded-lg px-2 py-1.5 text-xs transition-colors hover:bg-surface-hover"
              >
                <BeeSprite name={m.name} pose={memberBeePose(m)} size="xs" />
                <div className="min-w-0 flex-1">
                  <div className="flex min-w-0 items-center gap-1.5">
                    <span className="shrink-0 font-semibold text-foreground">@{m.name}</span>
                    <HeaderTooltip content={<span className="font-mono break-all">{m.model}</span>}>
                      <span className="min-w-0 truncate font-mono text-2xs text-text-tertiary">
                        {modelName(m.model)}
                      </span>
                    </HeaderTooltip>
                  </div>
                  {(m.activity || m.brief || m.reason) && (
                    <p className="truncate text-2xs text-muted-foreground">
                      {m.suspended && m.reason
                        ? parseMemberReason(m.reason).headline
                        : m.activity || plainPreview(m.brief, 200)}
                    </p>
                  )}
                </div>
                <MemberStatus member={m} />
                {m.session_id && (
                  <IconButton
                    size="xs"
                    label={t("sw.enter")}
                    onClick={() =>
                      m.session_id && navigateToSubagent(board.summary.root_id, m.session_id)
                    }
                  >
                    <ArrowUpRightIcon />
                  </IconButton>
                )}
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

// ---------- Mentions 胶囊节点曲线点名图 ----------

type NodePos = { x: number; y: number; w: number; h: number };

function layoutPills(
  nodes: { name: string }[],
  width: number,
): {
  pos: Map<string, NodePos>;
  height: number;
} {
  const nodeH = 28;
  const pillW = (name: string, maxW: number) => {
    const full = Math.max(84, 52 + Math.ceil(name.length * 7.2));
    return name === "coordinator" ? full : Math.min(maxW, full);
  };

  if (nodes.length <= 16) {
    const pos = new Map<string, NodePos>();
    const n = Math.max(1, nodes.length);
    const maxW = Math.min(160, Math.max(124, width / Math.max(3.6, Math.ceil(n / 2) + 0.5) - 6));
    const rx = Math.max(64, width / 2 - maxW / 2 - 14);
    const ry = n <= 2 ? 56 : Math.min(195, Math.max(105, n * 18));
    const cx = width / 2;
    const cy = ry + nodeH / 2 + 34;
    nodes.forEach((node, i) => {
      const a = -Math.PI / 2 + (2 * Math.PI * i) / n;
      pos.set(node.name, {
        x: cx + rx * Math.cos(a),
        y: cy + ry * Math.sin(a),
        w: pillW(node.name, maxW),
        h: nodeH,
      });
    });
    return { pos, height: cy + ry + nodeH / 2 + 34 };
  }

  // 超过 16 节点时采用分层交错网格
  const pos = new Map<string, NodePos>();
  const minW = 112;
  const perLine = Math.max(2, Math.floor(width / (minW + 12)));
  let y = 30;
  const coord = nodes.filter((n) => n.name === "coordinator");
  const rest = nodes.filter((n) => n.name !== "coordinator");
  const groups = coord.length ? [coord, rest] : [rest];
  for (const list of groups) {
    for (let i = 0; i < list.length; i += perLine) {
      const row = list.slice(i, i + perLine);
      const gap = width / (row.length + 1);
      const maxW = Math.min(148, Math.max(minW, gap - 10));
      row.forEach((n, j) => {
        pos.set(n.name, {
          x: gap * (j + 1),
          y: y + (row.length > 3 && j % 2 ? 12 : 0),
          w: pillW(n.name, maxW),
          h: nodeH,
        });
      });
      y += 62;
    }
    y += 22;
  }
  return { pos, height: y };
}

function edgeCurve(a: NodePos, b: NodePos) {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const len = Math.hypot(dx, dy) || 1;
  const nx = -dy / len;
  const ny = dx / len;
  const bend = 24;
  const mx = (a.x + b.x) / 2 + nx * bend;
  const my = (a.y + b.y) / 2 + ny * bend;

  const trim = (p: NodePos, q: { x: number; y: number }) => {
    const tx = q.x - p.x;
    const ty = q.y - p.y;
    const l = Math.hypot(tx, ty) || 1;
    const ux = tx / l;
    const uy = ty / l;
    const toBorder = Math.min(
      ux ? p.w / 2 / Math.abs(ux) : Infinity,
      uy ? p.h / 2 / Math.abs(uy) : Infinity,
    );
    const step = Math.min(0.45 * l, toBorder + 4);
    return { x: p.x + ux * step, y: p.y + uy * step };
  };

  const s1 = trim(a, { x: mx, y: my });
  const e1 = trim(b, { x: mx, y: my });
  return {
    d: `M${s1.x.toFixed(1)},${s1.y.toFixed(1)} Q${mx.toFixed(1)},${my.toFixed(1)} ${e1.x.toFixed(1)},${e1.y.toFixed(1)}`,
    mx,
    my,
    end: e1,
  };
}

function MentionsGraph({
  board,
  posts,
  cursor,
  options,
  width,
}: {
  board: SwarmBoard;
  posts: SwarmMessage[];
  cursor: number;
  options: SwarmReplay;
  width: number;
}) {
  const t = useT();
  const [focusNode, setFocusNode] = useState<string | null>(null);
  const [showAllLinks, setShowAllLinks] = useState(false);

  const { activity, edges, broadcasts, unaddressed } = useMemo(
    () => buildIndex(posts, options.broadcast),
    [posts, options.broadcast],
  );
  const current = posts[cursor];
  const seq = current?.seq ?? 0;

  const nodes = board.members
    .filter((m) => !isAuxiliary(m.kind))
    .map((m) => ({
      member: m,
      name: m.name,
      count: countAt(activity.get(m.name) ?? [], seq),
    }))
    .filter((node) => !options.hide_idle || node.count > 0 || node.name === "coordinator");

  const svgWidth = Math.max(340, Math.min(720, width - 16));
  const { pos, height } = useMemo(() => layoutPills(nodes, svgWidth), [nodes, svgWidth]);

  const activeLines = edges
    .flatMap((edge) => {
      const a = pos.get(edge.from);
      const b = pos.get(edge.to);
      const count = countAt(edge.events, seq);
      if (!a || !b || !count) return [];
      const directCount = countAt(edge.direct, seq);
      return [
        {
          ...edge,
          a,
          b,
          count,
          directCount,
          isCurrent: edge.events[count - 1] === seq,
        },
      ];
    })
    .sort((a, b) => b.count - a.count);

  const maxCount = activeLines[0]?.count ?? 1;
  const focused = focusNode && pos.has(focusNode) ? focusNode : null;
  const filteredLinks = focused
    ? activeLines.filter((l) => l.from === focused || l.to === focused)
    : activeLines;
  const shownLinks = showAllLinks ? filteredLinks : filteredLinks.slice(0, 6);

  return (
    <div className="flex flex-col gap-3 @min-[46rem]/swarm:grid @min-[46rem]/swarm:grid-cols-[minmax(0,1.35fr)_minmax(0,0.65fr)] @min-[46rem]/swarm:items-start">
      <div className="flex min-w-0 flex-col gap-2">
        <div className="rounded-xl bg-code p-2.5">
          {focused && (
            <div className="mb-1.5 flex items-center justify-between px-1 text-xs text-muted-foreground">
              <span>
                <strong className="font-medium text-foreground">@{focused}</strong> ·{" "}
                {filteredLinks.length}
              </span>
              <button
                type="button"
                onClick={() => setFocusNode(null)}
                className="text-brand hover:underline"
              >
                {t("sw.focus_clear")}
              </button>
            </div>
          )}

          <svg
            role="img"
            aria-label={t("sw.relations")}
            viewBox={`0 0 ${svgWidth} ${height}`}
            className="block w-full select-none"
          >
            <title>{t("sw.relations")}</title>
            <defs>
              <marker
                id="sw-arrow-default"
                viewBox="0 0 10 10"
                refX="8.5"
                refY="5"
                markerUnits="userSpaceOnUse"
                markerWidth="8"
                markerHeight="8"
                orient="auto-start-reverse"
              >
                <path
                  d="M1,1.2 L9,5 L1,8.8 Q2.6,5 1,1.2 z"
                  fill="color-mix(in srgb, var(--foreground) 45%, transparent)"
                />
              </marker>
              <marker
                id="sw-arrow-active"
                viewBox="0 0 10 10"
                refX="8.5"
                refY="5"
                markerUnits="userSpaceOnUse"
                markerWidth="8"
                markerHeight="8"
                orient="auto-start-reverse"
              >
                <path d="M1,1.2 L9,5 L1,8.8 Q2.6,5 1,1.2 z" fill="var(--brand)" />
              </marker>
            </defs>

            {/* 曲线方向边 */}
            {activeLines.map((line) => {
              const geom = edgeCurve(line.a, line.b);
              const related = !focused || line.from === focused || line.to === focused;
              const strokeWidth = 1 + (2.6 * line.count) / maxCount;
              const opacity = !related
                ? 0.08
                : line.isCurrent
                  ? 0.92
                  : line.directCount
                    ? 0.34
                    : 0.2;
              return (
                <g key={`${line.from}:${line.to}`}>
                  <path
                    d={geom.d}
                    fill="none"
                    stroke={line.isCurrent ? "var(--brand)" : "var(--foreground)"}
                    strokeWidth={strokeWidth}
                    strokeLinecap="round"
                    strokeOpacity={opacity}
                    strokeDasharray={line.directCount ? undefined : "4 4"}
                    markerEnd={`url(#${line.isCurrent ? "sw-arrow-active" : "sw-arrow-default"})`}
                  >
                    <title>
                      @{line.from} → @{line.to} · ×{line.count}
                    </title>
                  </path>
                  {line.count > 1 && related && (
                    <text
                      x={geom.mx}
                      y={geom.my + 3}
                      textAnchor="middle"
                      fontSize={11}
                      fontWeight={500}
                      fill="var(--muted-foreground)"
                      stroke="var(--background)"
                      strokeWidth={4}
                      paintOrder="stroke"
                    >
                      {line.count}
                    </text>
                  )}
                  {line.isCurrent && related && (
                    <circle
                      cx={geom.end.x}
                      cy={geom.end.y}
                      r={4}
                      fill="var(--brand)"
                      stroke="var(--background)"
                      strokeWidth={2}
                    />
                  )}
                </g>
              );
            })}

            {/* 蜜蜂胶囊节点 */}
            {nodes.map(({ name, member, count }) => {
              const p = pos.get(name);
              if (!p) return null;
              const hot = current?.author === name || focused === name;
              const dimmed =
                Boolean(focused) &&
                focused !== name &&
                !activeLines.some(
                  (l) =>
                    (l.from === focused && l.to === name) || (l.to === focused && l.from === name),
                );
              const st = memberState(member);
              const beeSrc = beeDataUrl(name, "landed", 0);
              const labelX = p.x - p.w / 2 + (beeSrc ? 33 : 20);
              const maxChars = Math.max(4, Math.floor((p.x + p.w / 2 - 6 - labelX) / 6.6));
              const displayName = name.length > maxChars ? `${name.slice(0, maxChars - 1)}…` : name;
              const hasUnaddressed = countAt(unaddressed.get(name) ?? [], seq) > 0;
              const bcastCount = options.broadcast ? 0 : countAt(broadcasts.get(name) ?? [], seq);
              const dotFill =
                st === "working"
                  ? "var(--brand)"
                  : st === "done"
                    ? "var(--success)"
                    : st === "interrupted" || st === "user"
                      ? "var(--warn)"
                      : "none";

              return (
                // biome-ignore lint/a11y/useSemanticElements: SVG g 无法改写为 HTML button
                <g
                  key={name}
                  role="button"
                  tabIndex={0}
                  aria-label={`@${name}`}
                  opacity={dimmed ? 0.24 : 1}
                  className="cursor-pointer transition-opacity"
                  onClick={() => setFocusNode((prev) => (prev === name ? null : name))}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" || e.key === " ") {
                      e.preventDefault();
                      setFocusNode((prev) => (prev === name ? null : name));
                    }
                  }}
                >
                  <title>
                    @{name} · {count} {t("sw.posts")} · {t(`sw.${st}`)}
                  </title>
                  {hasUnaddressed && (
                    <rect
                      x={p.x - p.w / 2 - 3.5}
                      y={p.y - p.h / 2 - 3.5}
                      width={p.w + 7}
                      height={p.h + 7}
                      rx={p.h / 2 + 3.5}
                      fill="none"
                      stroke="var(--border-strong)"
                      strokeDasharray="2 2.5"
                    />
                  )}
                  <rect
                    x={p.x - p.w / 2}
                    y={p.y - p.h / 2}
                    width={p.w}
                    height={p.h}
                    rx={p.h / 2}
                    fill={
                      hot
                        ? "color-mix(in srgb, var(--brand) 10%, var(--background))"
                        : "var(--background)"
                    }
                    stroke={hot ? "var(--brand)" : "var(--border)"}
                    strokeWidth={hot ? 1.5 : 1}
                    strokeDasharray={member.status === "killed" ? "2 2" : undefined}
                  />
                  {beeSrc && (
                    <image
                      href={beeSrc}
                      x={p.x - p.w / 2 + 8}
                      y={p.y - 8.5}
                      width={20}
                      height={17}
                    />
                  )}
                  <circle
                    cx={p.x - p.w / 2 + (beeSrc ? 28 : 12)}
                    cy={beeSrc ? p.y - 7 : p.y}
                    r={3}
                    fill={dotFill}
                    stroke={dotFill === "none" ? "var(--text-tertiary)" : undefined}
                    strokeWidth={dotFill === "none" ? 1.2 : undefined}
                  />
                  <text
                    x={labelX}
                    y={p.y + 4}
                    fontSize={12}
                    fontWeight={hot ? 600 : 500}
                    fill={
                      member.status === "killed" ? "var(--muted-foreground)" : "var(--foreground)"
                    }
                    textDecoration={member.status === "killed" ? "line-through" : undefined}
                  >
                    {displayName}
                  </text>
                  {bcastCount > 0 && (
                    <g>
                      <rect
                        x={p.x + p.w / 2 - 34}
                        y={p.y - p.h / 2 - 7}
                        width={38}
                        height={14}
                        rx={7}
                        fill="var(--background)"
                        stroke="var(--border-strong)"
                      />
                      <text
                        x={p.x + p.w / 2 - 15}
                        y={p.y - p.h / 2 + 3}
                        textAnchor="middle"
                        fontSize={10}
                        fontWeight={600}
                        fill="var(--muted-foreground)"
                      >
                        @all {bcastCount}
                      </text>
                    </g>
                  )}
                </g>
              );
            })}
          </svg>
        </div>

        {/* 图例 */}
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-2xs text-text-tertiary">
          <span className="inline-flex items-center gap-1.5">
            <span className="h-0.5 w-4 rounded-full bg-muted-foreground" />
            {t("sw.graph_legend_direct")}
          </span>
          <span className="inline-flex items-center gap-1.5">
            <span className="w-4 border-t border-dashed border-muted-foreground" />
            {t("sw.graph_legend_all")}
          </span>
          <span>{t("sw.graph_legend_focus")}</span>
        </div>
      </div>

      {/* 频次 Top 边折叠列表 */}
      {filteredLinks.length > 0 && (
        <div className="flex min-w-0 flex-col gap-1.5 rounded-xl bg-code p-3">
          <div className="flex items-center justify-between gap-2 text-xs">
            <span className="font-medium text-foreground">
              {focused ? `@${focused}` : t("sw.top_links")}
            </span>
            <span className="font-mono text-2xs tabular-nums text-text-tertiary">
              {filteredLinks.length}
            </span>
          </div>
          <div className="flex flex-col gap-0.5">
            {shownLinks.map((line) => (
              <div
                key={`${line.from}:${line.to}`}
                className={cn(
                  "flex items-center justify-between gap-2 rounded-lg px-2 py-1 text-xs",
                  line.isCurrent ? "bg-brand/10 font-medium text-brand" : "text-muted-foreground",
                )}
              >
                <span className="min-w-0 flex-1 truncate">
                  @{line.from} → @{line.to}
                </span>
                <span className="shrink-0 font-mono text-2xs tabular-nums">×{line.count}</span>
              </div>
            ))}
          </div>
          {filteredLinks.length > 6 && (
            <button
              type="button"
              onClick={() => setShowAllLinks((v) => !v)}
              className="self-start px-2 pt-0.5 text-xs text-muted-foreground transition-colors hover:text-foreground"
            >
              {showAllLinks ? t("sw.shorten") : `${t("sw.see_all")} (${filteredLinks.length})`}
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export default function Replay({ board }: { board: SwarmBoard }) {
  const t = useT();
  const { posts, error, loading } = useHistory(board.summary);
  const [step, setStep] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const [saving, setSaving] = useState(false);
  const controlId = useId();
  const hostRef = useRef<HTMLDivElement>(null);
  const [stageWidth, setStageWidth] = useState(520);

  const [options, setOptions] = useState<SwarmReplay>({
    hive: true,
    speed: 1,
    realtime: false,
    broadcast: false,
    hide_idle: false,
  });

  useLayoutEffect(() => {
    const node = hostRef.current;
    if (!node) return;
    const initial = Math.round(node.clientWidth);
    if (initial > 100) setStageWidth(initial);
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      const next = Math.round(entries[0]?.contentRect.width ?? 0);
      if (next > 100) setStageWidth(next);
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const last = Math.max(0, posts.length - 1);
  const cursor = Math.min(step ?? last, last);
  const current = posts[cursor];
  const isLive = step === null;
  const pct = last > 0 ? (cursor / last) * 100 : 100;

  const { activity } = useMemo(
    () => buildIndex(posts, options.broadcast),
    [posts, options.broadcast],
  );

  const seek = (pos: number | null) => {
    setPlaying(false);
    setStep(pos);
  };

  useEffect(() => {
    if (!playing) return;
    const delay =
      options.realtime && posts[cursor + 1]
        ? Math.max(100, Math.min(5000, posts[cursor + 1].at_ms - posts[cursor].at_ms))
        : 700;
    const timer = setTimeout(() => {
      if (cursor < last) setStep(cursor + 1);
      else {
        setStep(null);
        setPlaying(false);
      }
    }, delay / options.speed);
    return () => clearTimeout(timer);
  }, [cursor, playing, last, posts, options.realtime, options.speed]);

  const download = async () => {
    setSaving(true);
    try {
      const result = await queryBoard(board.summary, { export: options });
      if (result.gif) {
        const bytes = Uint8Array.from(atob(result.gif), (c) => c.charCodeAt(0));
        const url = URL.createObjectURL(new Blob([bytes], { type: "image/gif" }));
        const anchor = document.createElement("a");
        anchor.href = url;
        anchor.download = `swarm-${board.summary.swarm_id}.gif`;
        anchor.click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      }
    } catch (err) {
      toast.error(errorText(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3.5">
      <div ref={hostRef} className="mx-auto flex w-full max-w-3xl flex-col gap-3.5">
        {/* 2 行回放控制条 */}
        <div className="flex flex-col gap-2.5 rounded-xl bg-code p-3">
          {posts.length > 0 && (
            <div className="flex items-center gap-1.5">
              <IconButton
                size="xs"
                label={t("sw.first")}
                disabled={!cursor}
                onClick={() => seek(0)}
              >
                <SkipBackIcon />
              </IconButton>
              <IconButton
                size="xs"
                label={t("sw.previous")}
                disabled={!cursor}
                onClick={() => seek(cursor - 1)}
              >
                <ChevronLeftIcon />
              </IconButton>
              <IconButton
                size="xs"
                active={playing}
                label={t(playing ? "sw.pause" : "sw.play")}
                onClick={() => {
                  if (!playing && cursor === last) setStep(0);
                  setPlaying(!playing);
                }}
              >
                {playing ? <PauseIcon /> : <PlayIcon />}
              </IconButton>
              <IconButton
                size="xs"
                label={t("sw.forward")}
                disabled={cursor === last}
                onClick={() => seek(cursor + 1)}
              >
                <ChevronRightIcon />
              </IconButton>

              {/* 自定义范围滑块（与 SliderControl 同款美学） */}
              <div className="relative mx-1 flex h-6 min-w-16 flex-1 items-center">
                <div className="h-1.5 w-full overflow-hidden rounded-full bg-accent">
                  <div
                    className="h-full rounded-full bg-brand/80 transition-[width] duration-75"
                    style={{ width: `${pct}%` }}
                  />
                </div>
                <div
                  aria-hidden="true"
                  className="pointer-events-none absolute top-1/2 size-3 -translate-x-1/2 -translate-y-1/2 rounded-full bg-foreground ring-2 ring-code transition-[left] duration-75"
                  style={{ left: `${pct}%` }}
                />
                <input
                  aria-label={t("sw.timeline")}
                  type="range"
                  min={0}
                  max={last}
                  value={cursor}
                  onChange={(e) => seek(e.target.valueAsNumber)}
                  className="absolute inset-0 size-full cursor-pointer opacity-0"
                />
              </div>

              <button
                type="button"
                disabled={isLive}
                onClick={() => seek(null)}
                className={cn(
                  "inline-flex h-6 shrink-0 items-center gap-1.5 rounded-full px-2 text-2xs font-medium transition-colors",
                  isLive
                    ? "text-foreground"
                    : "text-muted-foreground hover:bg-accent hover:text-foreground",
                )}
              >
                <span
                  aria-hidden="true"
                  className={cn(
                    "size-1.5 rounded-full",
                    isLive ? "bg-success motion-safe:animate-pulse" : "bg-text-tertiary",
                  )}
                />
                {t("sw.latest")}
              </button>
            </div>
          )}

          <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5 text-xs text-muted-foreground">
            <fieldset
              aria-label={t("sw.graph")}
              className="m-0 inline-flex w-fit items-center gap-0.5 rounded-lg border-0 p-0.5 ring-1 ring-inset ring-border-subtle"
            >
              {(
                [
                  { value: true, label: "Hive" },
                  { value: false, label: t("sw.relations") },
                ] as const
              ).map((opt) => {
                const active = options.hive === opt.value;
                return (
                  <button
                    key={opt.label}
                    type="button"
                    aria-pressed={active}
                    onClick={() => setOptions({ ...options, hive: opt.value })}
                    className={cn(
                      "inline-flex h-6 shrink-0 items-center rounded-md px-2 text-2xs transition-colors",
                      active
                        ? "bg-accent font-medium text-foreground"
                        : "text-muted-foreground hover:text-foreground",
                    )}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </fieldset>

            {current && (
              <span className="font-mono text-2xs tabular-nums text-text-tertiary">
                #{current.seq} / {board.summary.head}
              </span>
            )}

            <div className="ml-auto flex flex-wrap items-center gap-x-2.5 gap-y-1.5">
              <label
                htmlFor={`${controlId}-idle`}
                className="flex cursor-pointer items-center gap-1.5 text-2xs"
              >
                <Switch
                  id={`${controlId}-idle`}
                  size="sm"
                  checked={options.hide_idle}
                  onCheckedChange={(v) => setOptions({ ...options, hide_idle: v })}
                />
                <span>{t("sw.idle_filter")}</span>
              </label>

              {!options.hive && (
                <label
                  htmlFor={`${controlId}-bcast`}
                  className="flex cursor-pointer items-center gap-1.5 text-2xs"
                >
                  <Switch
                    id={`${controlId}-bcast`}
                    size="sm"
                    checked={options.broadcast}
                    onCheckedChange={(v) => setOptions({ ...options, broadcast: v })}
                  />
                  <span>{t("sw.broadcast")}</span>
                </label>
              )}

              <label
                htmlFor={`${controlId}-rt`}
                className="flex cursor-pointer items-center gap-1.5 text-2xs"
              >
                <Switch
                  id={`${controlId}-rt`}
                  size="sm"
                  checked={options.realtime}
                  onCheckedChange={(v) => setOptions({ ...options, realtime: v })}
                />
                <span>{t("sw.realtime")}</span>
              </label>

              <Button
                variant="ghost"
                size="xs"
                aria-label={t("sw.speed")}
                className="font-mono text-2xs tabular-nums"
                onClick={() =>
                  setOptions({ ...options, speed: options.speed >= 8 ? 1 : options.speed * 2 })
                }
              >
                {options.speed}×
              </Button>

              <Button
                variant="secondary"
                size="xs"
                disabled={saving || !posts.length}
                onClick={download}
              >
                <DownloadIcon data-icon="inline-start" />
                {t("sw.savegif")}
              </Button>
            </div>
          </div>
        </div>

        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}

        {loading ? (
          <p className="py-8 text-center text-xs text-muted-foreground">…</p>
        ) : !posts.length ? (
          <p className="py-8 text-center text-xs text-muted-foreground">{t("sw.empty")}</p>
        ) : (
          <>
            {options.hive ? (
              <HiveMap
                board={board}
                current={current}
                activity={activity}
                seq={current?.seq ?? 0}
                hideIdle={options.hide_idle}
                width={stageWidth}
              />
            ) : (
              <MentionsGraph
                board={board}
                posts={posts}
                cursor={cursor}
                options={options}
                width={stageWidth}
              />
            )}

            {/* 当前回放帖子完整摘要卡 */}
            {current && (
              <div className="flex flex-col gap-1.5 rounded-xl bg-code p-3.5">
                <div className="flex flex-wrap items-baseline gap-2 text-xs">
                  <span className="font-semibold text-foreground">@{current.author}</span>
                  {current.channel !== "main" && (
                    <span className="rounded bg-brand/10 px-1.5 py-px font-mono text-2xs text-brand">
                      #{current.channel}
                    </span>
                  )}
                  {current.recipients.length > 0 && (
                    <span className="inline-flex items-center gap-1 text-muted-foreground">
                      <ArrowRightIcon className="size-3 text-text-tertiary" />
                      <span>{current.recipients.map((r) => `@${r}`).join(" ")}</span>
                    </span>
                  )}
                  <time className="ml-auto shrink-0 font-mono text-2xs tabular-nums text-text-tertiary">
                    #{current.seq} · {shortClock(current.at_ms)}
                  </time>
                </div>
                <div className="max-h-40 overflow-y-auto">
                  {(() => {
                    const body =
                      current.recipients.length || current.broadcast
                        ? stripLeadingMentions(current.text)
                        : current.text;
                    const parsedBrief = parseBriefPost(body);
                    return parsedBrief ? (
                      <BriefPostContent key={current.seq} parsed={parsedBrief} defaultExpanded />
                    ) : (
                      <PostMarkdown text={body} />
                    );
                  })()}
                </div>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}
