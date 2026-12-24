// moc 原创几何矢量蜜蜂图标体系（SVG，28×24 画布）：
// 与 MocLogo / lucide 共用圆角几何与 1.5px 线宽气质，适配浅/深色主题与视网膜屏；
// 协调者佩戴极简几何金冠，工蜂按名称稳定映射至低饱和编辑色盘，
// 支持振翅（working / wait）、停落（landed）、休眠（parked）与告警（error）五种姿态。

import { type CSSProperties, useId } from "react";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";

export type BeePose = "working" | "wait" | "landed" | "parked" | "error";

const QUEEN_TONE = "#e4b348";
const WORKER_PALETTE = [
  "#6b92e6", // moc 蓝灰
  "#57ae80", // 鼠尾草绿
  "#9682e4", // 柔和鸢尾紫
  "#dc816b", // 陶土珊瑚
  "#4ea4ae", // 静谧青灰
  "#d47da0", // 雾感玫瑰
  "#d6a248", // 暖琥珀
  "#8cae55", // 苔藓绿
] as const;

function hashName(name: string): number {
  let h = 7;
  for (let i = 0; i < name.length; i++) {
    h = (h * 31 + name.charCodeAt(i)) >>> 0;
  }
  return h;
}

/** 成员专属低饱和色，供占比条与柔灰头像底色复用。 */
export function beeColor(name: string): string {
  if (name === "coordinator") return QUEEN_TONE;
  return WORKER_PALETTE[hashName(name) % WORKER_PALETTE.length];
}

/** 头像方格底色：全部落在 moc 原生 bg-code 柔灰面上，仅混入极轻色相区分成员。 */
export function beeTileStyle(name: string): CSSProperties {
  const tone = beeColor(name);
  const weight = name === "coordinator" ? "13%" : "9%";
  return {
    backgroundColor: `color-mix(in srgb, ${tone} ${weight}, var(--code-bg))`,
  };
}

/** 由 SwarmMember 运行态映射蜜蜂姿态：中断态静止告警，已完工态清醒停落。 */
export function memberBeePose(
  m: Pick<SwarmMember, "status" | "suspended" | "reason" | "done">,
): BeePose {
  if (m.status === "killed") return "landed";
  if (m.suspended || (m.status === "stopped" && !m.done)) return "error";
  if (m.reason === "waiting_for_user") return "wait";
  if (m.status === "working") return "working";
  if (m.done) return "landed";
  return "parked";
}

// ---------- SVG 几何常量（28×24 视口） ----------

const BODY_CX = 13.6;
const BODY_CY = 14.8;
const BODY_RX = 7.1;
const BODY_RY = 4.85;
const INK = "#1e1e23";
const STRIPE_1 = "M12.7 9.6C11.8 12.6 11.8 17.0 12.7 20.0H14.7C13.8 17.0 13.8 12.6 14.7 9.6Z";
const STRIPE_2 = "M16.5 9.6C15.6 12.6 15.6 17.0 16.5 20.0H18.4C17.5 17.0 17.5 12.6 18.4 9.6Z";
const TAIL_CAP = "M19.5 10.6C18.9 13.0 18.9 16.6 19.5 19.0H21.4V10.6Z";
const CROWN_PATH = "M7.6 10.1L6.9 6.0L9.2 7.8L10.7 4.9L12.2 7.8L14.0 6.2L13.1 10.0Z";

// 独立矢量 Data URL 缓存（上限 256 条），供 MentionsGraph SVG <image> 复用，零 Canvas 依赖。
const svgDataUrlCache = new Map<string, string>();

export function beeDataUrl(
  name: string,
  pose: BeePose = "landed",
  _frame: 0 | 1 = 0,
): string | null {
  const key = `${name}\0${pose}`;
  const cached = svgDataUrlCache.get(key);
  if (cached !== undefined) return cached;
  if (svgDataUrlCache.size >= 256) svgDataUrlCache.clear();

  const body = beeColor(name);
  const queen = name === "coordinator";
  const flying = pose === "working" || pose === "wait";
  const asleep = pose === "parked";
  const errored = pose === "error";

  const wingsBack = flying
    ? `<ellipse cx="17.8" cy="7.5" rx="2.5" ry="3.9" transform="rotate(26 17.8 7.5)" fill="rgba(255,255,255,0.62)" stroke="rgba(30,30,35,0.34)" stroke-width="1.25"/>`
    : "";
  const wingsFront = flying
    ? `<ellipse cx="14.5" cy="6.6" rx="2.8" ry="4.4" transform="rotate(11 14.5 6.6)" fill="rgba(255,255,255,0.82)" stroke="rgba(30,30,35,0.42)" stroke-width="1.3"/>`
    : `<ellipse cx="16.6" cy="9.0" rx="3.9" ry="2.0" transform="rotate(-14 16.6 9.0)" fill="rgba(255,255,255,0.78)" stroke="rgba(30,30,35,0.38)" stroke-width="1.25"/>`;
  const headOrnament = queen
    ? `<path d="${CROWN_PATH}" fill="#f4cf66" stroke="${INK}" stroke-width="1.3" stroke-linejoin="round"/>`
    : `<path d="M8.5 10.4Q7.3 7.5 5.6 7.0M10.9 9.9Q10.5 7.0 9.1 6.1" fill="none" stroke="rgba(30,30,35,0.65)" stroke-width="1.35" stroke-linecap="round"/>`;
  const eye =
    asleep || errored
      ? `<path d="M8.0 14.4Q9.2 15.4 10.4 14.4" fill="none" stroke="${INK}" stroke-width="1.35" stroke-linecap="round"/>`
      : `<circle cx="9.2" cy="14.2" r="1.2" fill="${INK}"/><circle cx="8.85" cy="13.8" r="0.38" fill="#ffffff"/>`;
  const badge = asleep
    ? `<path d="M2.4 4.2H5.4L2.4 7.6H5.4" fill="none" stroke="rgba(112,112,112,0.78)" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>`
    : errored
      ? `<path d="M4.0 3.5V6.6" stroke="#d97706" stroke-width="1.6" stroke-linecap="round"/><circle cx="4.0" cy="8.7" r="0.9" fill="#d97706"/>`
      : "";

  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 28 24">` +
    `<defs><clipPath id="b"><ellipse cx="${BODY_CX}" cy="${BODY_CY}" rx="${BODY_RX}" ry="${BODY_RY}"/></clipPath></defs>` +
    `<path d="M20.4 14.8H22.8" stroke="rgba(30,30,35,0.68)" stroke-width="1.5" stroke-linecap="round"/>` +
    wingsBack +
    `<ellipse cx="${BODY_CX}" cy="${BODY_CY}" rx="${BODY_RX}" ry="${BODY_RY}" fill="${body}"/>` +
    `<g clip-path="url(#b)">` +
    `<ellipse cx="12.2" cy="12.0" rx="4.5" ry="1.35" fill="rgba(255,255,255,0.28)"/>` +
    `<path d="${STRIPE_1}" fill="${INK}"/><path d="${STRIPE_2}" fill="${INK}"/><path d="${TAIL_CAP}" fill="${INK}"/>` +
    `</g>` +
    `<ellipse cx="${BODY_CX}" cy="${BODY_CY}" rx="${BODY_RX}" ry="${BODY_RY}" fill="none" stroke="${INK}" stroke-width="1.45"/>` +
    eye +
    headOrnament +
    wingsFront +
    badge +
    `</svg>`;

  const url = `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`;
  svgDataUrlCache.set(key, url);
  return url;
}

const SPRITE_DIM = {
  xs: { w: 18, h: 15 },
  sm: { w: 24, h: 21 },
  md: { w: 30, h: 26 },
  lg: { w: 46, h: 40 },
} as const;

export function BeeSprite({
  name,
  pose = "landed",
  size = "md",
  bob = false,
  animated = size !== "xs",
  className,
}: {
  name: string;
  pose?: BeePose;
  size?: keyof typeof SPRITE_DIM;
  bob?: boolean;
  /** 微缩尺寸（xs，18×15）默认静态渲染，避免行尾胶囊与顶栏微章各提升双振翅 GPU 合成层。 */
  animated?: boolean;
  className?: string;
}) {
  const clipId = useId();
  const { w, h } = SPRITE_DIM[size];
  const body = beeColor(name);
  const queen = name === "coordinator";
  const flying = pose === "working" || pose === "wait";
  const asleep = pose === "parked";
  const errored = pose === "error";

  const bodyContent = (
    <>
      <defs>
        <clipPath id={clipId}>
          <ellipse cx={BODY_CX} cy={BODY_CY} rx={BODY_RX} ry={BODY_RY} />
        </clipPath>
      </defs>

      {/* 尾针 */}
      <path
        d="M20.4 14.8H22.8"
        stroke="currentColor"
        strokeOpacity="0.62"
        strokeWidth="1.5"
        strokeLinecap="round"
      />

      {/* 身体底色 + 裁切条纹 + 顶部柔高光 */}
      <ellipse cx={BODY_CX} cy={BODY_CY} rx={BODY_RX} ry={BODY_RY} fill={body} />
      <g clipPath={`url(#${clipId})`}>
        <ellipse cx="12.2" cy="12.0" rx="4.5" ry="1.35" fill="#ffffff" fillOpacity="0.28" />
        <path d={STRIPE_1} fill={INK} />
        <path d={STRIPE_2} fill={INK} />
        <path d={TAIL_CAP} fill={INK} />
      </g>
      <ellipse
        cx={BODY_CX}
        cy={BODY_CY}
        rx={BODY_RX}
        ry={BODY_RY}
        fill="none"
        stroke={INK}
        strokeWidth="1.45"
      />

      {/* 眼睛 */}
      {asleep || errored ? (
        <path
          d="M8.0 14.4Q9.2 15.4 10.4 14.4"
          fill="none"
          stroke={INK}
          strokeWidth="1.35"
          strokeLinecap="round"
        />
      ) : (
        <>
          <circle cx="9.2" cy="14.2" r="1.2" fill={INK} />
          <circle cx="8.85" cy="13.8" r="0.38" fill="#ffffff" />
        </>
      )}

      {/* 蜂后金冠 / 工蜂触角 */}
      {queen ? (
        <path d={CROWN_PATH} fill="#f4cf66" stroke={INK} strokeWidth="1.3" strokeLinejoin="round" />
      ) : (
        <path
          d="M8.5 10.4Q7.3 7.5 5.6 7.0M10.9 9.9Q10.5 7.0 9.1 6.1"
          fill="none"
          stroke="currentColor"
          strokeOpacity="0.65"
          strokeWidth="1.35"
          strokeLinecap="round"
        />
      )}

      {/* 静止态收翅 */}
      {!flying && (
        <ellipse
          cx="16.6"
          cy="9.0"
          rx="3.9"
          ry="2.0"
          transform="rotate(-14 16.6 9.0)"
          className="fill-white/75 stroke-foreground/38 dark:fill-white/30 dark:stroke-white/42"
          strokeWidth="1.25"
        />
      )}

      {/* 休眠 z / 中断告警 ! */}
      {asleep && (
        <path
          d="M2.4 4.2H5.4L2.4 7.6H5.4"
          fill="none"
          stroke="currentColor"
          strokeOpacity="0.48"
          strokeWidth="1.25"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      )}
      {errored && (
        <>
          <path d="M4.0 3.5V6.6" stroke="var(--warn)" strokeWidth="1.6" strokeLinecap="round" />
          <circle cx="4.0" cy="8.7" r="0.9" fill="var(--warn)" />
        </>
      )}
    </>
  );

  // 飞行态且启用动效时将前后翅拆为独立 HTML 级 <svg> 叠加层，使旋转 transform 完全走 GPU Compositor，
  // 避免单张 SVG 内部 <g> 动画触发 144Hz 主线程光栅化重绘；微缩尺寸（xs）默认静态单 SVG，零额外合成层。
  if (flying && animated) {
    return (
      <span
        aria-hidden="true"
        data-pose={pose}
        style={{ width: w, height: h }}
        className={cn(
          "moc-bee-sprite relative inline-block shrink-0 select-none overflow-visible text-foreground",
          bob && "moc-bee-bob",
          className,
        )}
      >
        <svg
          aria-hidden="true"
          xmlns="http://www.w3.org/2000/svg"
          viewBox="0 0 28 24"
          width={w}
          height={h}
          className="moc-bee-wing-back pointer-events-none absolute inset-0 overflow-visible"
        >
          <ellipse
            cx="17.8"
            cy="7.5"
            rx="2.5"
            ry="3.9"
            transform="rotate(26 17.8 7.5)"
            className="fill-white/60 stroke-foreground/35 dark:fill-white/25 dark:stroke-white/40"
            strokeWidth="1.25"
          />
        </svg>
        <svg
          aria-hidden="true"
          xmlns="http://www.w3.org/2000/svg"
          viewBox="0 0 28 24"
          width={w}
          height={h}
          className="pointer-events-none absolute inset-0 overflow-visible"
        >
          {bodyContent}
        </svg>
        <svg
          aria-hidden="true"
          xmlns="http://www.w3.org/2000/svg"
          viewBox="0 0 28 24"
          width={w}
          height={h}
          className="moc-bee-wing-front pointer-events-none absolute inset-0 overflow-visible"
        >
          <ellipse
            cx="14.5"
            cy="6.6"
            rx="2.8"
            ry="4.4"
            transform="rotate(11 14.5 6.6)"
            className="fill-white/80 stroke-foreground/42 dark:fill-white/35 dark:stroke-white/48"
            strokeWidth="1.3"
          />
        </svg>
      </span>
    );
  }

  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 28 24"
      width={w}
      height={h}
      aria-hidden="true"
      data-pose={pose}
      className={cn(
        "moc-bee-sprite inline-block shrink-0 select-none overflow-visible text-foreground",
        bob && animated && "moc-bee-bob",
        className,
      )}
    >
      {flying && (
        <ellipse
          cx="17.8"
          cy="7.5"
          rx="2.5"
          ry="3.9"
          transform="rotate(26 17.8 7.5)"
          className="fill-white/60 stroke-foreground/35 dark:fill-white/25 dark:stroke-white/40"
          strokeWidth="1.25"
        />
      )}
      {bodyContent}
      {flying && (
        <ellipse
          cx="14.5"
          cy="6.6"
          rx="2.8"
          ry="4.4"
          transform="rotate(11 14.5 6.6)"
          className="fill-white/80 stroke-foreground/42 dark:fill-white/35 dark:stroke-white/48"
          strokeWidth="1.3"
        />
      )}
    </svg>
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
      ? "size-7 rounded-lg"
      : size === "sm"
        ? "size-10 rounded-xl"
        : size === "lg"
          ? "size-14 rounded-xl"
          : "size-10 rounded-xl";
  const spriteSize = size === "xs" ? "xs" : size === "sm" ? "sm" : size === "lg" ? "lg" : "md";

  return (
    <span
      aria-hidden="true"
      style={beeTileStyle(name)}
      className={cn(
        "relative grid shrink-0 place-items-center transition-shadow",
        boxCls,
        selected ? "ring-[1.5px] ring-foreground" : "ring-1 ring-inset ring-border-subtle",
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
    "left-[3px] top-[5px]",
    "left-[19px] top-[4px]",
    "left-[11px] top-[20px]",
  ] as const;
  return (
    <span
      aria-hidden="true"
      className={cn(
        "relative grid size-10 shrink-0 place-items-center rounded-xl bg-code transition-shadow",
        selected ? "ring-[1.5px] ring-foreground" : "ring-1 ring-inset ring-border-subtle",
      )}
    >
      <span className="relative size-10">
        {trio.map((name, i) => (
          <span key={name} className={cn("absolute", positions[i])}>
            <BeeSprite name={name} pose="landed" size="xs" />
          </span>
        ))}
      </span>
    </span>
  );
}

/** 紧凑矢量蜜蜂成员标签（用于运行中任务与线程行尾）。 */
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
        "inline-flex h-[22px] max-w-full shrink-0 items-center gap-1 rounded-full bg-accent pl-1.5 pr-2 text-2xs font-medium text-foreground/85 whitespace-nowrap",
        className,
      )}
    >
      <BeeSprite name={name} pose={pose} size="xs" />
      <span className="truncate">{name}</span>
    </span>
  );
}
