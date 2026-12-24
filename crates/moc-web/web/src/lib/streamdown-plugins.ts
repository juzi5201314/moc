// 自实现 Streamdown 代码高亮插件：
// @streamdown/code 顶层 `import "shiki"`（全量语言注册表），vite 只能给 300+ 种
// grammar 各发懒 chunk——全部压进二进制；这里转发 lib/highlight 的 19 语言懒加载 core。
// 流式未闭合长代码块做节流（≤5Hz）与前缀行零闪烁复用，避免 60Hz 全量 JS 正则高亮拖垮主线程。
// mermaid 块由 components/ai-elements/mermaid-block 作为自定义渲染器处理。

import type { ThemedToken, TokensResult } from "shiki/core";
import type { CodeHighlighterPlugin, HighlightOptions } from "streamdown";
import {
  DARK_THEME,
  ensureLang,
  isLangReady,
  LIGHT_THEME,
  resolveLang,
  supportedLanguages,
  tokenize,
} from "./highlight";

/** 流式未闭合代码超过该字符数后启用节流 + 前缀行复用。 */
const STREAM_THROTTLE_MIN_CHARS = 512;
/** 流式未闭合长代码块两次完整 Shiki 高亮的最小间隔（约 5Hz）。 */
const STREAM_HIGHLIGHT_INTERVAL_MS = 200;
/** 流式快照表上限（同时进行的流式代码块屈指可数，有界防泄漏）。 */
const STREAM_CACHE_CAP = 16;
/** 流式身份前缀取样长度：同一增长中的代码块开头字符保持不变。 */
const STREAM_KEY_PREFIX_CHARS = 96;

type StreamSnapshot = {
  code: string;
  lineCount: number;
  result: TokensResult;
  at: number;
  timer?: ReturnType<typeof setTimeout>;
  pendingCode?: string;
  pendingCallback?: (result: TokensResult) => void;
};

const streamSnapshots = new Map<string, StreamSnapshot>();

function streamKeyOf(lang: string, code: string): string {
  return `${lang}\0${code.slice(0, STREAM_KEY_PREFIX_CHARS)}`;
}

function countLines(code: string): number {
  let count = 1;
  for (let i = 0; i < code.length; i++) {
    if (code.charCodeAt(i) === 10) count++;
  }
  return count;
}

/**
 * 复用上一次高亮结果中未变化的完整前缀行，仅将末尾新增/变动行组装为纯文本 token，
 * 保证两次 Shiki 节流间隔之间逐字丝滑显示且不闪烁。
 */
export function mergeStreamingTokens(previous: StreamSnapshot, nextCode: string): TokensResult {
  const stableLines = Math.max(0, previous.lineCount - 1);
  const reused = previous.result.tokens.slice(0, stableLines);

  // 定位第 stableLines 行的起始偏移
  let offset = 0;
  let seen = 0;
  while (seen < stableLines && offset < nextCode.length) {
    const nl = nextCode.indexOf("\n", offset);
    if (nl < 0) {
      offset = nextCode.length;
      break;
    }
    offset = nl + 1;
    seen++;
  }

  const tailText = nextCode.slice(offset);
  const tailLines = tailText.split("\n");
  const merged: ThemedToken[][] = reused.slice();
  let cursor = offset;
  for (const line of tailLines) {
    merged.push(line.length > 0 ? [{ content: line, offset: cursor }] : []);
    cursor += line.length + 1;
  }
  return {
    bg: previous.result.bg,
    fg: previous.result.fg,
    rootStyle: previous.result.rootStyle,
    themeName: previous.result.themeName,
    tokens: merged,
  };
}

function saveStreamSnapshot(key: string, code: string, result: TokensResult, now: number): void {
  const existing = streamSnapshots.get(key);
  if (existing?.timer !== undefined) {
    clearTimeout(existing.timer);
  }
  if (!existing && streamSnapshots.size >= STREAM_CACHE_CAP) {
    const oldestKey = streamSnapshots.keys().next().value;
    if (oldestKey !== undefined) {
      const oldest = streamSnapshots.get(oldestKey);
      if (oldest?.timer !== undefined) clearTimeout(oldest.timer);
      streamSnapshots.delete(oldestKey);
    }
  }
  streamSnapshots.set(key, {
    code,
    lineCount: countLines(code),
    result,
    at: now,
  });
}

function clearStreamSnapshot(key: string): void {
  const existing = streamSnapshots.get(key);
  if (!existing) return;
  if (existing.timer !== undefined) clearTimeout(existing.timer);
  streamSnapshots.delete(key);
}

/** 测试辅助：重置流式高亮快照与定时器。 */
export function resetStreamingHighlightState(): void {
  for (const entry of streamSnapshots.values()) {
    if (entry.timer !== undefined) clearTimeout(entry.timer);
  }
  streamSnapshots.clear();
}

export const codePlugin = {
  name: "shiki",
  type: "code-highlighter",
  getSupportedLanguages: supportedLanguages,
  getThemes: () => [LIGHT_THEME, DARK_THEME] as [string, string],
  supportsLanguage: (language: string) => resolveLang(language) !== null,
  // 命中已加载语言同步返回；流式未闭合长代码块做节流与前缀行复用，闭合后立刻全量高亮并入缓存。
  highlight(
    { code, language, isIncomplete }: HighlightOptions,
    callback?: (result: TokensResult) => void,
  ): TokensResult | null {
    const name = resolveLang(language);
    if (!name) return null;

    if (!isLangReady(name)) {
      if (callback) {
        void ensureLang(name).then((ok) => {
          if (ok) {
            const result = tokenize(code, name, { cache: !isIncomplete });
            if (result) callback(result);
          }
        });
      }
      return null;
    }

    const streamKey = streamKeyOf(name, code);

    if (!isIncomplete) {
      clearStreamSnapshot(streamKey);
      return tokenize(code, name, { cache: true });
    }

    const now = Date.now();
    const existing = streamSnapshots.get(streamKey);

    if (
      code.length > STREAM_THROTTLE_MIN_CHARS &&
      existing &&
      code.startsWith(existing.code) &&
      now - existing.at < STREAM_HIGHLIGHT_INTERVAL_MS
    ) {
      existing.pendingCode = code;
      existing.pendingCallback = callback;
      if (existing.timer === undefined && callback) {
        const delay = Math.max(16, STREAM_HIGHLIGHT_INTERVAL_MS - (now - existing.at));
        existing.timer = setTimeout(() => {
          existing.timer = undefined;
          const latestCode = existing.pendingCode;
          const latestCallback = existing.pendingCallback;
          existing.pendingCode = undefined;
          existing.pendingCallback = undefined;
          if (!latestCode) return;
          const fresh = tokenize(latestCode, name, { cache: false });
          if (fresh) {
            saveStreamSnapshot(streamKey, latestCode, fresh, Date.now());
            latestCallback?.(fresh);
          }
        }, delay);
      }
      return mergeStreamingTokens(existing, code);
    }

    // 流式中间态不写入长期 LRU 缓存，避免一次性前缀挤出历史代码块的稳定缓存。
    const fresh = tokenize(code, name, { cache: false });
    if (fresh && code.length >= STREAM_KEY_PREFIX_CHARS) {
      saveStreamSnapshot(streamKey, code, fresh, now);
    }
    return fresh;
  },
} satisfies CodeHighlighterPlugin;
