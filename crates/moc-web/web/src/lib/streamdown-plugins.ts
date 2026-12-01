// 自实现 Streamdown 代码高亮插件：
// @streamdown/code 顶层 `import "shiki"`（全量语言注册表），vite 只能给 300+ 种
// grammar 各发懒 chunk——全部压进二进制；这里转发 lib/highlight 的 19 语言懒加载 core。
// mermaid 块由 components/ai-elements/mermaid-block 作为自定义渲染器处理。

import type { TokensResult } from "shiki/core";
import type { CodeHighlighterPlugin, HighlightOptions } from "streamdown";
import {
  DARK_THEME,
  ensureLang,
  LIGHT_THEME,
  resolveLang,
  supportedLanguages,
  tokenize,
} from "./highlight";

export const codePlugin = {
  name: "shiki",
  type: "code-highlighter",
  getSupportedLanguages: supportedLanguages,
  getThemes: () => [LIGHT_THEME, DARK_THEME] as [string, string],
  supportsLanguage: (language: string) => resolveLang(language) !== null,
  // 命中已加载语言同步返回；未就绪返回 null 并异步加载后经 callback 回补（streamdown 既有协议）。
  highlight(
    { code, language }: HighlightOptions,
    callback?: (result: TokensResult) => void,
  ): TokensResult | null {
    const name = resolveLang(language);
    if (!name) return null;
    const hit = tokenize(code, name);
    if (hit) return hit;
    if (callback) {
      void ensureLang(name).then((ok) => {
        if (ok) {
          const result = tokenize(code, name);
          if (result) callback(result);
        }
      });
    }
    return null;
  },
} satisfies CodeHighlighterPlugin;
