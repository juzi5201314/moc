// KaTeX 与 @streamdown/math 按需懒加载：首屏不下载也不解析 KaTeX JS/CSS，
// 仅当正文包含数学定界符（$…$ / $$…$$ / \(…\) / \[…\]）时动态导入并模块级缓存。

import type { MathPlugin } from "streamdown";

let cached: MathPlugin | null = null;
let loading: Promise<MathPlugin | null> | null = null;

/** 轻量判断 Markdown 正文是否可能包含数学公式语法。 */
export function hasMathSyntax(text: unknown): boolean {
  if (typeof text !== "string" || text.length < 3) return false;
  const firstDollar = text.indexOf("$");
  if (firstDollar !== -1 && text.indexOf("$", firstDollar + 1) !== -1) return true;
  return text.includes("\\(") || text.includes("\\[");
}

export function getLoadedMathPlugin(): MathPlugin | null {
  return cached;
}

export function loadMathPlugin(): Promise<MathPlugin | null> {
  if (cached) return Promise.resolve(cached);
  loading ??= Promise.all([import("@streamdown/math"), import("katex/dist/katex.min.css")])
    .then(([{ createMathPlugin }]) => {
      cached = createMathPlugin({ singleDollarTextMath: true });
      return cached;
    })
    .catch(() => {
      loading = null;
      return null;
    });
  return loading;
}
