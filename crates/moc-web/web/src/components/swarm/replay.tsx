// 图谱只建一次有序事件索引；拖动和播放仅按当前水位查询成员和边，不重扫对话。
import {
  ChevronLeftIcon,
  ChevronRightIcon,
  DownloadIcon,
  HexagonIcon,
  PauseIcon,
  PlayIcon,
} from "lucide-react";
import { useEffect, useId, useMemo, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { SegmentedControl } from "@/components/settings/settings-controls";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SwarmBoard, SwarmMessage, SwarmReplay } from "@/protocol/types";
import { errorText, isAuxiliary, queryBoard, useHistory } from "./data";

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
  const edges = new Map<string, { from: string; to: string; events: number[] }>();
  for (const p of posts) {
    if (p.control) continue;
    const times = activity.get(p.author) ?? [];
    times.push(p.seq);
    activity.set(p.author, times);
    if (p.broadcast && !broadcast) continue;
    for (const name of p.recipients) {
      const key = `${p.author}:${name}`;
      const edge = edges.get(key) ?? { from: p.author, to: name, events: [] };
      edge.events.push(p.seq);
      edges.set(key, edge);
    }
  }
  return { activity, edges: Array.from(edges.values()) };
}

function Graph({
  board,
  posts,
  cursor,
  options,
}: {
  board: SwarmBoard;
  posts: SwarmMessage[];
  cursor: number;
  options: SwarmReplay;
}) {
  const t = useT();
  const { activity, edges } = useMemo(
    () => buildIndex(posts, options.broadcast),
    [posts, options.broadcast],
  );
  const current = posts[cursor];
  const seq = current?.seq ?? 0;
  const nodes = board.members
    .filter((m) => !isAuxiliary(m.kind))
    .map((m) => ({
      name: m.name,
      group: m.group || t("sw.coordinator"),
      count: countAt(activity.get(m.name) ?? [], seq),
    }))
    .filter((node) => !options.hide_idle || node.count > 0);
  const groups = new Map<string, typeof nodes>();
  for (const node of nodes) {
    const list = groups.get(node.group) ?? [];
    list.push(node);
    groups.set(node.group, list);
  }
  if (options.hive)
    return (
      <div className="flex flex-col gap-4">
        {Array.from(groups, ([group, items]) => (
          <section key={group} className="flex flex-col gap-2">
            <h3 className="text-xs font-medium text-muted-foreground">{group}</h3>
            <div className="flex flex-wrap items-center gap-1.5">
              {items.map((node) => (
                <div
                  key={node.name}
                  className={cn(
                    "flex min-w-0 items-center gap-1.5 rounded-lg bg-code px-2 py-1.5 text-ui",
                    current?.author === node.name && "bg-brand/10 text-brand",
                  )}
                >
                  <HexagonIcon aria-hidden="true" className="size-3.5 shrink-0" />
                  <span className="truncate">{node.name}</span>
                  <span className="font-mono text-2xs text-text-tertiary">{node.count}</span>
                </div>
              ))}
            </div>
          </section>
        ))}
      </div>
    );
  const radius = Math.max(115, nodes.length * 10);
  const points = new Map(
    nodes.map((node, i) => {
      const angle = (i * 2 * Math.PI) / nodes.length;
      return [node.name, { x: Math.sin(angle) * radius, y: -Math.cos(angle) * radius }];
    }),
  );
  const size = radius + 64;
  const lines = edges.flatMap((edge) => {
    const a = points.get(edge.from);
    const b = points.get(edge.to);
    const count = countAt(edge.events, seq);
    return a && b && count ? [{ ...edge, a, b, count }] : [];
  });
  return (
    <div className="flex flex-col gap-2">
      <svg
        role="img"
        aria-label={t("sw.relations")}
        viewBox={`${-size} ${-size} ${2 * size} ${2 * size}`}
        className="w-full"
      >
        <title>{t("sw.relations")}</title>
        {lines.map(({ a, b, from, to, count, events }) => (
          <line
            key={`${from}:${to}`}
            x1={a.x}
            y1={a.y}
            x2={b.x}
            y2={b.y}
            stroke="currentColor"
            strokeWidth={1 + Math.log2(count)}
            strokeLinecap="round"
            className={events[count - 1] === seq ? "text-brand" : "text-muted-foreground/25"}
          >
            <title>
              {from} → {to} · {count}
            </title>
          </line>
        ))}
        {nodes.map(({ name, count }) => {
          const pos = points.get(name);
          if (!pos) return null;
          return (
            <g
              key={name}
              transform={`translate(${pos.x} ${pos.y})`}
              className={current?.author === name ? "text-brand" : "text-foreground"}
            >
              <title>
                {name} · {count}
              </title>
              <circle r={6 + Math.min(6, Math.sqrt(count))} fill="currentColor" />
              <text y={pos.y >= 0 ? 26 : -16} fill="currentColor" textAnchor="middle" fontSize={12}>
                {name.length > 13 ? `${name.slice(0, 12)}…` : name}
              </text>
            </g>
          );
        })}
      </svg>
      {lines.map(({ from, to, count }) => (
        <p key={`${from}:${to}`} className="flex gap-2 text-xs text-muted-foreground">
          <span className="min-w-0 flex-1 truncate">
            {from} → {to}
          </span>
          <span className="tabular-nums">×{count}</span>
        </p>
      ))}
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
  const [options, setOptions] = useState<SwarmReplay>({
    hive: true,
    speed: 1,
    realtime: false,
    broadcast: false,
    hide_idle: false,
  });
  const last = Math.max(0, posts.length - 1);
  const cursor = Math.min(step ?? last, last);
  const current = posts[cursor];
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
    } catch (error) {
      toast.error(errorText(error));
    } finally {
      setSaving(false);
    }
  };
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SegmentedControl
          ariaLabel={t("sw.graph")}
          size="xs"
          value={options.hive ? "hive" : "links"}
          options={[
            { value: "hive", label: "Hive" },
            { value: "links", label: t("sw.relations") },
          ]}
          onChange={(mode) => setOptions({ ...options, hive: mode === "hive" })}
        />
        <Button variant="secondary" size="xs" disabled={saving || !posts.length} onClick={download}>
          <DownloadIcon data-icon="inline-start" />
          {t("sw.savegif")}
        </Button>
      </div>
      <div className="flex flex-wrap gap-2 text-xs text-muted-foreground">
        {(
          [
            ["hide_idle", "sw.idle_filter"],
            ["broadcast", "sw.broadcast"],
            ["realtime", "sw.realtime"],
          ] as const
        ).map(([key, label]) => (
          <label key={key} htmlFor={`${controlId}-${key}`} className="flex items-center gap-1.5">
            <Checkbox
              id={`${controlId}-${key}`}
              checked={options[key]}
              onCheckedChange={(v) => setOptions({ ...options, [key]: v === true })}
            />
            {t(label)}
          </label>
        ))}
      </div>
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
      {loading ? (
        <p className="text-xs text-muted-foreground">…</p>
      ) : !posts.length ? (
        <p className="text-xs text-muted-foreground">{t("sw.empty")}</p>
      ) : (
        <>
          <div className="flex flex-col gap-1.5 rounded-xl bg-code p-2">
            <div className="flex flex-wrap items-center gap-1">
              <IconButton
                size="xs"
                label={t("sw.previous")}
                disabled={!cursor}
                onClick={() => seek(cursor - 1)}
              >
                <ChevronLeftIcon />
              </IconButton>
              <IconButton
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
              <Button
                variant="ghost"
                size="xs"
                aria-label={t("sw.speed")}
                onClick={() =>
                  setOptions({ ...options, speed: options.speed >= 8 ? 1 : options.speed * 2 })
                }
              >
                {options.speed}×
              </Button>
              <span className="ml-auto font-mono text-2xs text-text-tertiary">
                #{current?.seq} / {board.summary.head}
              </span>
              <Button variant="ghost" size="xs" disabled={step === null} onClick={() => seek(null)}>
                {t("sw.latest")}
              </Button>
            </div>
            <input
              className="w-full accent-brand"
              aria-label={t("sw.timeline")}
              type="range"
              min={0}
              max={last}
              value={cursor}
              onChange={(e) => seek(e.target.valueAsNumber)}
            />
            {current && (
              <p className="line-clamp-2 text-xs text-muted-foreground">
                @{current.author} · {current.text}
              </p>
            )}
          </div>
          <Graph board={board} posts={posts} cursor={cursor} options={options} />
        </>
      )}
    </div>
  );
}
