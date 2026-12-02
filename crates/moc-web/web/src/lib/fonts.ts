import italicUrl from "@/assets/fonts/MapleMono-NF-CN-Italic.woff2?url";
import mediumUrl from "@/assets/fonts/MapleMono-NF-CN-Medium.woff2?url";
import regularUrl from "@/assets/fonts/MapleMono-NF-CN-Regular.woff2?url";
import semiboldUrl from "@/assets/fonts/MapleMono-NF-CN-SemiBold.woff2?url";

/** WebUI 全局内置默认字体家族名（与 index.css 中的 @font-face 保持一致）。 */
export const DEFAULT_FONT_FAMILY = "Maple Mono NF CN";

/** 正文与界面元素字体栈：优先使用内嵌 Maple Mono NF CN，缺失字符再回退到系统字体。 */
export const DEFAULT_FONT_SANS =
  '"Maple Mono NF CN", -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei UI", "Microsoft YaHei", "Noto Sans SC", monospace, sans-serif';

/** 代码、diff、编辑器与终端字体栈：统一使用内嵌 Maple Mono NF CN。 */
export const DEFAULT_FONT_MONO =
  '"Maple Mono NF CN", ui-monospace, "SF Mono", "Cascadia Mono", Menlo, Consolas, monospace';

export type EmbeddedFontFace = {
  readonly style: "normal" | "italic";
  readonly weight: string;
  readonly url: string;
};

/** 内嵌 WOFF2 字面清单，供沙盒 Widget iframe 等独立文档注入 @font-face。 */
export const EMBEDDED_FONT_FACES: readonly EmbeddedFontFace[] = [
  { style: "normal", weight: "100 450", url: regularUrl },
  { style: "normal", weight: "451 550", url: mediumUrl },
  { style: "normal", weight: "551 900", url: semiboldUrl },
  { style: "italic", weight: "100 900", url: italicUrl },
];
