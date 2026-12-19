// 蜂群像素蜜蜂精灵（22×18 整数像素离屏绘制并缓存）：
// 协调者为带金冠的蜂后，其余成员按名称哈希映射至 12 色系工蜂；
// 支持振翅（working/wait）、停落（landed）与休眠（parked）姿态，并在无 Canvas 2D 环境下降级。

import type { CSSProperties } from "react";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";

export type BeePose = "working" | "wait" | "landed" | "parked" | "error";

const BEE_W = 22;
const BEE_H = 18;
const HUE_PALETTE = [12, 150, 262, 330, 196, 228, 96, 28, 290, 175, 350, 60] as const;

function hashName(name: string): number {
  let h = 7;
  for (let i = 0; i < name.length; i++) {
    h = (h * 31 + name.charCodeAt(i)) >>> 0;
  }
  return h;
}

function hueOf(name: string): number {
  return name === "coordinator" ? 46 : HUE_PALETTE[hashName(name) % HUE_PALETTE.length];
}

function hslToHex(h: number, s: number, l: number): string {
  const hh = ((h % 360) + 360) % 360;
  const ss = s / 100;
  const ll = l / 100;
  const a = ss * Math.min(ll, 1 - ll);
  const f = (n: number) => {
    const k = (n + hh / 30) % 12;
    return ll - a * Math.max(-1, Math.min(k - 3, Math.min(9 - k, 1)));
  };
  return `#${[f(0), f(8), f(4)]
    .map((v) =>
      Math.round(v * 255)
        .toString(16)
        .padStart(2, "0"),
    )
    .join("")}`;
}

function shiftHue(h: number, target: number, amount: number): number {
  const delta = ((target - h + 540) % 360) - 180;
  return h + delta * amount;
}

/** 成员专属色，供占比进度条与浅色头像底色复用。 */
export function beeColor(name: string): string {
  return hslToHex(hueOf(name), 78, 60);
}

const QUEEN_HEX_BG = encodeURIComponent(
  "<svg xmlns='http://www.w3.org/2000/svg' width='28' height='24.25' viewBox='0 0 28 24.25'><path d='M14 0l12.12 7v14l-12.12 7L1.88 21V7z' fill='none' stroke='rgba(255,255,255,0.08)' stroke-width='1.2'/></svg>",
).replace(/'/g, "%27");

/** 头像方格底色：协调者为暗色细六边形底，成员按主题卡片色混入柔和色相。 */
export function beeTileStyle(name: string): CSSProperties {
  if (name === "coordinator") {
    return {
      backgroundColor: "#1c1b22",
      backgroundImage: `url("data:image/svg+xml,${QUEEN_HEX_BG}")`,
    };
  }
  return {
    backgroundColor: `color-mix(in srgb, ${beeColor(name)} 18%, var(--card))`,
  };
}

/** 由 SwarmMember 运行态映射像素蜜蜂姿态：中断态静止告警，不再振翅；已完工态清醒停落。 */
export function memberBeePose(
  m: Pick<SwarmMember, "status" | "suspended" | "reason" | "done">,
): BeePose {
  if (m.status === "killed") return "landed";
  if (m.suspended) return "error";
  if (m.reason === "waiting_for_user") return "wait";
  if (m.status === "working") return "working";
  if (m.done) return "landed";
  return "parked";
}

function drawBeeCanvas(name: string, pose: BeePose, frame: 0 | 1): string | null {
  if (typeof document === "undefined") return null;
  let canvas: HTMLCanvasElement;
  let ctx: CanvasRenderingContext2D | null;
  try {
    canvas = document.createElement("canvas");
    canvas.width = BEE_W;
    canvas.height = BEE_H;
    ctx = canvas.getContext("2d");
  } catch {
    return null;
  }
  if (!ctx) return null;

  ctx.imageSmoothingEnabled = false;
  ctx.clearRect(0, 0, BEE_W, BEE_H);

  const h = hueOf(name);
  const ramp = {
    spec: hslToHex(shiftHue(h, 55, 0.28), 96, 90),
    hi: hslToHex(shiftHue(h, 55, 0.18), 90, 74),
    mid: hslToHex(h, 78, 60),
    sh: hslToHex(shiftHue(h, 265, 0.22), 58, 44),
    ol: hslToHex(shiftHue(h, 265, 0.35), 42, 19),
    skh: hslToHex(shiftHue(h, 265, 0.15), 20, 30),
    sk: hslToHex(shiftHue(h, 265, 0.3), 24, 18),
    skd: hslToHex(shiftHue(h, 265, 0.45), 32, 10),
  };

  const queen = name === "coordinator";
  const landed = pose === "landed" || pose === "parked" || pose === "error";
  const asleep = pose === "parked";
  const errored = pose === "error";

  const px = (x: number, y: number, color: string) => {
    if (x < 0 || y < 0 || x >= BEE_W || y >= BEE_H) return;
    ctx.fillStyle = color;
    ctx.fillRect(x, y, 1, 1);
  };

  const cx = 11;
  const cy = 10.5;
  const rx = 7.3;
  const ry = 4.8;
  const inside = (x: number, y: number) => {
    const nx = (x + 0.5 - cx) / rx;
    const ny = (y + 0.5 - cy) / ry;
    return nx * nx + ny * ny <= 1;
  };
  const lightLen = Math.hypot(-0.42, -0.62, 0.66);
  const lx = -0.42 / lightLen;
  const ly = -0.62 / lightLen;
  const lz = 0.66 / lightLen;
  const n4: readonly [number, number][] = [
    [1, 0],
    [-1, 0],
    [0, 1],
    [0, -1],
  ];

  const rows = (spec: readonly [number, number, number][]) => {
    const pts: [number, number][] = [];
    for (const [y, x0, x1] of spec) {
      for (let x = x0; x <= x1; x++) pts.push([x, y]);
    }
    return pts;
  };

  const drawWing = (pts: readonly [number, number][], glint: boolean) => {
    const set = new Set(pts.map(([x, y]) => `${x},${y}`));
    for (const [x, y] of pts) {
      const edge = n4.some(([dx, dy]) => !set.has(`${x + dx},${y + dy}`));
      px(x, y, edge ? "rgba(140,160,192,0.9)" : "rgba(255,255,255,0.74)");
    }
    if (glint) {
      const interior = pts
        .filter(([x, y]) => !n4.some(([dx, dy]) => !set.has(`${x + dx},${y + dy}`)))
        .sort((a, b) => a[1] - b[1] || a[0] - b[0]);
      if (interior[0]) px(interior[0][0], interior[0][1], "#ffffff");
    }
  };

  let backWing: [number, number][] | null = null;
  let frontWing: [number, number][];
  if (landed) {
    frontWing = rows([
      [5, 14, 17],
      [6, 13, 18],
    ]);
  } else if (frame === 0) {
    backWing = rows([
      [1, 16, 17],
      [2, 16, 18],
      [3, 15, 18],
      [4, 15, 17],
      [5, 15, 16],
    ]);
    frontWing = rows([
      [0, 13, 14],
      [1, 12, 15],
      [2, 11, 15],
      [3, 11, 14],
      [4, 11, 13],
      [5, 11, 12],
    ]);
  } else {
    backWing = rows([
      [3, 16, 18],
      [4, 15, 19],
      [5, 16, 18],
    ]);
    frontWing = rows([
      [3, 13, 16],
      [4, 12, 17],
      [5, 12, 17],
      [6, 13, 15],
    ]);
  }

  if (backWing) drawWing(backWing, false);

  const isStripe = (x: number, y: number) => {
    const ny = (y + 0.5 - cy) / ry;
    const u = x + 0.5 + 1.15 * ny * ny;
    return (u > 10.6 && u < 12.5) || (u > 14.3 && u < 16.1) || u > 17.9;
  };

  for (let y = 0; y < BEE_H; y++) {
    for (let x = 0; x < BEE_W; x++) {
      if (!inside(x, y)) continue;
      const nx = (x + 0.5 - cx) / rx;
      const ny = (y + 0.5 - cy) / ry;
      const rr = Math.min(1, nx * nx + ny * ny);
      const nz = Math.sqrt(1 - rr);
      const intensity = nx * lx + ny * ly + nz * lz;
      const color = isStripe(x, y)
        ? intensity > 0.8
          ? ramp.skh
          : intensity > 0.3
            ? ramp.sk
            : ramp.skd
        : intensity > 0.965
          ? ramp.spec
          : intensity > 0.78
            ? ramp.hi
            : intensity > 0.26
              ? ramp.mid
              : ramp.sh;
      px(x, y, color);
    }
  }

  for (let y = 0; y < BEE_H; y++) {
    for (let x = 0; x < BEE_W; x++) {
      if (inside(x, y)) continue;
      const neighbors = n4.filter(([dx, dy]) => inside(x + dx, y + dy));
      if (!neighbors.length) continue;
      const nx = (x + 0.5 - cx) / rx;
      const ny = (y + 0.5 - cy) / ry;
      const len = Math.hypot(nx, ny) || 1;
      const dir = (nx / len) * lx + (ny / len) * ly;
      const nextToStripe = neighbors.some(([dx, dy]) => isStripe(x + dx, y + dy));
      px(x, y, dir > 0.5 && !nextToStripe ? ramp.sh : ramp.ol);
    }
  }

  // 尾针与表情
  px(19, 10, ramp.ol);
  px(20, 10, ramp.ol);
  if (asleep || errored) {
    px(6, 10, ramp.ol);
    px(7, 10, ramp.ol);
  } else {
    px(6, 9, "#ffffff");
    px(7, 9, ramp.skd);
    px(6, 10, ramp.skd);
    px(7, 10, ramp.skd);
  }
  px(5, 11, "rgba(255,128,150,0.55)");
  px(4, 11, "rgba(255,128,150,0.35)");

  // 蜂后金冠 / 工蜂触角
  if (queen) {
    for (const [x, y] of [
      [5, 5],
      [6, 5],
      [7, 5],
      [8, 5],
      [9, 5],
    ]) {
      px(x, y, "#f7ce5b");
    }
    px(5, 4, "#ffe9a6");
    px(7, 4, "#ffe9a6");
    px(9, 4, "#ffe9a6");
    px(7, 3, "#ffe9a6");
    px(5, 5, "#c98a2b");
    px(9, 5, "#c98a2b");
    px(7, 5, "#e4566a");
  } else {
    px(7, 5, ramp.ol);
    px(6, 4, ramp.ol);
    px(5, 3, ramp.ol);
    px(4, 3, ramp.sk);
    px(9, 5, ramp.ol);
    px(9, 4, ramp.ol);
    px(9, 3, ramp.ol);
    px(8, 2, ramp.sk);
  }

  drawWing(frontWing, true);

  if (asleep) {
    for (const [x, y] of [
      [0, 0],
      [1, 0],
      [2, 0],
      [3, 0],
      [2, 1],
      [1, 2],
      [0, 3],
      [1, 3],
      [2, 3],
      [3, 3],
    ]) {
      px(x, y, "#8c90a6");
    }
  } else if (errored) {
    for (const [x, y] of [
      [1, 0],
      [2, 0],
      [1, 1],
      [2, 1],
      [1, 2],
      [2, 2],
      [1, 4],
      [2, 4],
    ]) {
      px(x, y, "#d97706");
    }
  }

  try {
    return canvas.toDataURL();
  } catch {
    return null;
  }
}

// 有界缓存（上限 512 帧），按成员与姿态按需生成像素蜜蜂 Data URL，避免重复逐像素绘制。
const spriteUrlCache = new Map<string, string | null>();

export function beeDataUrl(
  name: string,
  pose: BeePose = "landed",
  frame: 0 | 1 = 0,
): string | null {
  const key = `${name}\0${pose}\0${frame}`;
  const cached = spriteUrlCache.get(key);
  if (cached !== undefined) return cached;
  if (spriteUrlCache.size >= 512) spriteUrlCache.clear();
  const url = drawBeeCanvas(name, pose, frame);
  spriteUrlCache.set(key, url);
  return url;
}

const SPRITE_DIM = {
  xs: { w: 22, h: 18 },
  sm: { w: 33, h: 27 },
  md: { w: 44, h: 36 },
  lg: { w: 66, h: 54 },
} as const;

export function BeeSprite({
  name,
  pose = "landed",
  size = "md",
  bob = false,
  className,
}: {
  name: string;
  pose?: BeePose;
  size?: keyof typeof SPRITE_DIM;
  bob?: boolean;
  className?: string;
}) {
  const { w, h } = SPRITE_DIM[size];
  const f0 = beeDataUrl(name, pose, 0);
  const animated = pose === "working" || pose === "wait";
  const f1 = animated ? beeDataUrl(name, pose, 1) : null;

  if (!f0) {
    return (
      <span
        aria-hidden="true"
        className={cn("inline-block shrink-0 rounded-full", className)}
        style={{ width: Math.min(w, 12), height: Math.min(h, 12), backgroundColor: beeColor(name) }}
      />
    );
  }

  return (
    <span
      aria-hidden="true"
      data-pose={pose}
      className={cn(
        "moc-bee-sprite relative inline-block shrink-0",
        bob && "moc-bee-bob",
        className,
      )}
      style={{ width: w, height: h }}
    >
      <img
        src={f0}
        alt=""
        width={w}
        height={h}
        draggable={false}
        className="absolute inset-0 size-full select-none [image-rendering:pixelated]"
      />
      {f1 && (
        <img
          src={f1}
          alt=""
          width={w}
          height={h}
          draggable={false}
          className="moc-bee-wing-alt absolute inset-0 size-full select-none [image-rendering:pixelated]"
        />
      )}
    </span>
  );
}

export function BeeTile({
  name,
  pose = "landed",
  size = "md",
  statusDot,
  selected = false,
  className,
}: {
  name: string;
  pose?: BeePose;
  size?: "xs" | "sm" | "md" | "lg";
  statusDot?: "working" | "warn" | "done" | null;
  selected?: boolean;
  className?: string;
}) {
  const boxCls =
    size === "xs"
      ? "h-7 w-8 rounded-lg"
      : size === "sm"
        ? "size-11 rounded-lg"
        : size === "lg"
          ? "h-[60px] w-[68px] rounded-xl"
          : "h-11 w-[50px] rounded-[10px]";
  const spriteSize = size === "xs" ? "xs" : size === "sm" ? "sm" : size === "lg" ? "lg" : "md";

  return (
    <span
      aria-hidden="true"
      style={beeTileStyle(name)}
      className={cn(
        "relative grid shrink-0 place-items-center transition-shadow",
        boxCls,
        selected ? "ring-2 ring-foreground" : "ring-1 ring-inset ring-border-subtle",
        className,
      )}
    >
      <BeeSprite name={name} pose={pose} size={spriteSize} />
      {statusDot && (
        <span
          className={cn(
            "absolute -right-0.5 -bottom-0.5 size-2.5 rounded-full ring-2 ring-background",
            statusDot === "working" ? "bg-brand" : statusDot === "warn" ? "bg-warn" : "bg-success",
          )}
        />
      )}
    </span>
  );
}

/** 迷你三蜂群徽标（用于团队筛选条里的 All 瓷砖）。 */
export function MiniSwarmTile({
  names,
  selected = false,
}: {
  names: readonly string[];
  selected?: boolean;
}) {
  const trio = names.slice(0, 3);
  const positions = [
    "left-[3px] top-[6px]",
    "left-[19px] top-[3px]",
    "left-[11px] top-[21px]",
  ] as const;
  return (
    <span
      aria-hidden="true"
      className={cn(
        "relative grid size-11 shrink-0 place-items-center rounded-lg bg-accent transition-shadow",
        selected ? "ring-2 ring-foreground" : "ring-1 ring-inset ring-border-subtle",
      )}
    >
      <span className="relative size-11">
        {trio.map((name, i) => (
          <span key={name} className={cn("absolute", positions[i])}>
            <BeeSprite name={name} pose="landed" size="xs" />
          </span>
        ))}
      </span>
    </span>
  );
}

/** 紧凑 1× 蜜蜂成员标签（用于分组行与任务行尾）。 */
export function BeeChip({
  name,
  pose = "landed",
  className,
}: {
  name: string;
  pose?: BeePose;
  className?: string;
}) {
  return (
    <span
      title={`@${name}`}
      className={cn(
        "inline-flex h-5.5 max-w-full shrink-0 items-center gap-1 rounded-full bg-accent pl-1 pr-2 text-2xs font-medium text-foreground whitespace-nowrap",
        className,
      )}
    >
      <BeeSprite name={name} pose={pose} size="xs" />
      <span className="truncate">{name}</span>
    </span>
  );
}
