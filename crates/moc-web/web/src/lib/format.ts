// 展示用的小型格式化函数：相对时间、耗时、token 数。

import { currentLocale, t } from "@/lib/i18n";

/** 「刚刚 / 41分钟 / 3小时 / 1天 / 2天」（en: `just now / 41m / 3h / 1d / 2mo`）。 */
export function relativeTime(atMs: number, now = Date.now()): string {
  const diff = Math.max(0, now - atMs);
  if (diff < 60_000) return t("rel.now");
  if (diff < 3_600_000) return t("rel.min", { n: Math.floor(diff / 60_000) });
  if (diff < 86_400_000) return t("rel.hour", { n: Math.floor(diff / 3_600_000) });
  if (diff < 30 * 86_400_000) return t("rel.day", { n: Math.floor(diff / 86_400_000) });
  if (diff < 365 * 86_400_000) return t("rel.month", { n: Math.floor(diff / (30 * 86_400_000)) });
  return t("rel.year", { n: Math.floor(diff / (365 * 86_400_000)) });
}

/** 毫秒 → `850ms` / `3.2s` / `2m05s` / `1h05m`（与 TUI `labels::duration` 一致）。 */
export function formatDuration(ms: number): string {
  const safe = Math.max(0, Math.round(ms));
  if (safe < 1000) return `${safe}ms`;
  if (safe < 60_000) return `${Math.floor(safe / 1000)}.${Math.floor((safe % 1000) / 100)}s`;
  if (safe < 3_600_000) {
    const minutes = Math.floor(safe / 60_000);
    const rest = Math.floor((safe % 60_000) / 1000);
    return `${minutes}m${String(rest).padStart(2, "0")}s`;
  }
  const hours = Math.floor(safe / 3_600_000);
  const minutes = Math.floor((safe % 3_600_000) / 60_000);
  return `${hours}h${String(minutes).padStart(2, "0")}m`;
}

/** token 数 → `980` / `12.3k` / `1.2M`。 */
export function formatTokens(count: number): string {
  if (count < 1000) return String(count);
  if (count < 1_000_000) return `${(count / 1000).toFixed(count < 10_000 ? 1 : 0)}k`;
  return `${(count / 1_000_000).toFixed(1)}M`;
}

/** token 净变化：减少用 U+2212 减号，与 DiffStat 同符号。 */
export function formatTokenDelta(before: number, after: number): string {
  if (after === before) return "0";
  const magnitude = formatTokens(Math.abs(after - before));
  return after < before ? `−${magnitude}` : `+${magnitude}`;
}

const clockFormatters: Partial<Record<"zh" | "en", Intl.DateTimeFormat>> = {};

export function clockTime(atMs: number): string {
  const date = new Date(atMs);
  if (Number.isNaN(date.getTime())) return date.toLocaleTimeString();
  const locale = currentLocale();
  let formatter = clockFormatters[locale];
  if (!formatter) {
    formatter = new Intl.DateTimeFormat(locale === "zh" ? "zh-CN" : "en-US", {
      timeZone: "UTC",
      hour: "2-digit",
      minute: "2-digit",
    });
    clockFormatters[locale] = formatter;
  }
  // 由 Date 按当前系统时区和当时的夏令时取本地时分，缓存的格式化器只负责语言与钟制。
  return formatter.format((date.getHours() * 60 + date.getMinutes()) * 60_000);
}

/** 字节数 → `512 B` / `1.25 KiB` / `3.40 MiB`（与 core `inspect::size` 同口径）。 */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 1024) return `${Math.max(0, Math.round(bytes))} B`;
  const units = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
  let value = bytes;
  for (const unit of units) {
    value /= 1024;
    if (value < 1024 || unit === "EiB") return `${value.toFixed(2)} ${unit}`;
  }
  return `${bytes} B`;
}

/** UNIX 毫秒 → 本地时区紧凑日期时间 `YYYY-MM-DD HH:mm:ss`。 */
export function localDateTime(atMs: number): string {
  const date = new Date(atMs);
  if (Number.isNaN(date.getTime())) return "—";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export type Breadcrumb = { name: string; path: string };

export function breadcrumbs(path: string): Breadcrumb[] {
  if (!path) return [];
  const isWin = /^[a-zA-Z]:\\/.test(path);
  if (isWin) {
    const parts = path.split("\\").filter(Boolean);
    const crumbs: Breadcrumb[] = [];
    let current = "";
    for (let i = 0; i < parts.length; i++) {
      if (i === 0) {
        current = `${parts[i]}\\`;
        crumbs.push({ name: parts[i], path: current });
      } else {
        current = `${current}${current.endsWith("\\") ? "" : "\\"}${parts[i]}`;
        crumbs.push({ name: parts[i], path: current });
      }
    }
    return crumbs;
  }
  const parts = path.split("/").filter(Boolean);
  const crumbs: Breadcrumb[] = [{ name: "/", path: "/" }];
  let current = "";
  for (const part of parts) {
    current += `/${part}`;
    crumbs.push({ name: part, path: current });
  }
  return crumbs;
}
