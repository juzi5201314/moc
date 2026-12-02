import { describe, expect, it } from "vitest";
import { DEFAULT_FONT_SANS } from "@/lib/fonts";
import { type DiagramColors, mermaidConfig, tint } from "./mermaid-theme";
import type { FigureTokens } from "./svg-figure";

const tokens: FigureTokens = {
  fg: "#111111",
  muted: "#222222",
  border: "#333333",
  surface: "#444444",
  accent: "#555555",
  success: "#666666",
  warning: "#777777",
  error: "#888888",
};

const colors: DiagramColors = { background: "#000000", palette: ["#ff0000", "#00ff00"] };

describe("mermaid 主题", () => {
  it("用 base 主题，颜色读图元令牌", () => {
    const config = mermaidConfig(tokens, colors, true);
    expect(config.theme).toBe("base");
    expect(config.securityLevel).toBe("strict");
    expect(config.suppressErrorRendering).toBe(true);
    expect(config.fontFamily).toBe(DEFAULT_FONT_SANS);
    expect(mermaidConfig(tokens, colors, true, '"Inter", sans-serif').fontFamily).toBe(
      '"Inter", sans-serif',
    );
    const theme = config.themeVariables;
    expect(theme?.background).toBe("transparent");
    expect(theme?.darkMode).toBe(true);
    expect(theme?.primaryTextColor).toBe(tokens.fg);
    expect(theme?.primaryBorderColor).toBe(tokens.border);
    expect(theme?.lineColor).toBe(tokens.muted);
    expect(theme?.arrowheadColor).toBe(tokens.muted);
    expect(theme?.actorBorder).toBe(tokens.accent);
    expect(theme?.sequenceNumberColor).toBe(colors.background);
    // 嵌套对象颜色字段显式给全，防止 mermaid Theme.calculate 二次覆盖后由浅色默认主题补缺。
    expect(theme?.radar?.axisColor).toBe(tokens.muted);
    expect(theme?.radar?.graticuleColor).toBe(tokens.border);
    expect(theme?.cynefin?.textColor).toBe(tokens.fg);
    expect(theme?.cynefin?.labelColor).toBe(tokens.fg);
    expect(theme?.cynefin?.boundaryColor).toBe(tokens.muted);
    expect(theme?.cynefin?.arrowColor).toBe(tokens.muted);
  });

  it("分类色循环取调色板，填充面是混进底色的淡色", () => {
    const theme = mermaidConfig(tokens, colors, true).themeVariables;
    expect(theme?.pie1).toBe("#ff0000");
    expect(theme?.pie3).toBe("#ff0000");
    expect(theme?.cScaleInv1).toBe("#00ff00");
    expect(theme?.cScale0).toBe(tint("#ff0000", "#000000", 0.3));
    expect(tint("#ff0000", "#000000", 0.3)).toBe("#4d0000");
    expect(tint("#fff", "#000000", 0.5)).toBe("#808080");
  });
});