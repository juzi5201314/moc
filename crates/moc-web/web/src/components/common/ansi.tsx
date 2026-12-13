// 轻量零依赖 ANSI SGR 渲染器：替代 ansi-to-react（及其 CJS 兼容壳与 anser 依赖），
// 支持标准 8/16 色、256 色、24-bit 真彩、常见文本装饰（粗体/暗淡/斜体/下划线/反显/删除线），
// 并剥离非 SGR 的 CSI/OSC 控制序列。

import type { CSSProperties, ReactElement } from "react";

// 标准 16 色表（前 8 为常规色，后 8 为高亮色；与 anser 默认调色板一致，浅/深背景均可读）。
const ANSI_16: readonly string[] = [
  "rgb(0, 0, 0)",
  "rgb(187, 0, 0)",
  "rgb(0, 187, 0)",
  "rgb(187, 187, 0)",
  "rgb(0, 0, 187)",
  "rgb(187, 0, 187)",
  "rgb(0, 187, 187)",
  "rgb(255, 255, 255)",
  "rgb(85, 85, 85)",
  "rgb(255, 85, 85)",
  "rgb(0, 255, 0)",
  "rgb(255, 255, 85)",
  "rgb(85, 85, 255)",
  "rgb(255, 85, 255)",
  "rgb(85, 255, 255)",
  "rgb(255, 255, 255)",
];

const CUBE_LEVELS = [0, 95, 135, 175, 215, 255] as const;

function color256(index: number): string | undefined {
  if (!Number.isInteger(index) || index < 0 || index > 255) return undefined;
  if (index < 16) return ANSI_16[index];
  if (index < 232) {
    const n = index - 16;
    const r = CUBE_LEVELS[Math.floor(n / 36)];
    const g = CUBE_LEVELS[Math.floor((n % 36) / 6)];
    const b = CUBE_LEVELS[n % 6];
    return `rgb(${r}, ${g}, ${b})`;
  }
  const gray = 8 + (index - 232) * 10;
  return `rgb(${gray}, ${gray}, ${gray})`;
}

function clampByte(n: number): number {
  return Number.isFinite(n) ? Math.max(0, Math.min(255, Math.trunc(n))) : 0;
}

type SgrState = {
  fg?: string;
  bg?: string;
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
  inverse: boolean;
  hidden: boolean;
  strike: boolean;
};

function resetState(state: SgrState): void {
  state.fg = undefined;
  state.bg = undefined;
  state.bold = false;
  state.dim = false;
  state.italic = false;
  state.underline = false;
  state.inverse = false;
  state.hidden = false;
  state.strike = false;
}

function applySgr(state: SgrState, rawParams: string): void {
  const tokens = rawParams === "" ? ["0"] : rawParams.split(";");
  for (let i = 0; i < tokens.length; i += 1) {
    const token = tokens[i];
    // 兼容 ISO 8613-6 冒号子参数（如 38:5:196 或 38:2::255:0:0）。
    if (token.includes(":")) {
      const sub = token.split(":").map((part) => (part === "" ? 0 : Number.parseInt(part, 10)));
      const head = sub[0];
      if (head === 38 || head === 48) {
        const isFg = head === 38;
        if (sub[1] === 5 && sub.length >= 3) {
          const c = color256(sub[2]);
          if (c) {
            if (isFg) state.fg = c;
            else state.bg = c;
          }
        } else if (sub[1] === 2 && sub.length >= 5) {
          const offset = sub.length >= 6 ? 3 : 2;
          const c = `rgb(${clampByte(sub[offset])}, ${clampByte(sub[offset + 1])}, ${clampByte(sub[offset + 2])})`;
          if (isFg) state.fg = c;
          else state.bg = c;
        }
      }
      continue;
    }

    const code = token === "" ? 0 : Number.parseInt(token, 10);
    if (Number.isNaN(code)) continue;

    if (code === 0) {
      resetState(state);
    } else if (code === 1) {
      state.bold = true;
    } else if (code === 2) {
      state.dim = true;
    } else if (code === 3) {
      state.italic = true;
    } else if (code === 4) {
      state.underline = true;
    } else if (code === 7) {
      state.inverse = true;
    } else if (code === 8) {
      state.hidden = true;
    } else if (code === 9) {
      state.strike = true;
    } else if (code === 21 || code === 22) {
      state.bold = false;
      state.dim = false;
    } else if (code === 23) {
      state.italic = false;
    } else if (code === 24) {
      state.underline = false;
    } else if (code === 27) {
      state.inverse = false;
    } else if (code === 28) {
      state.hidden = false;
    } else if (code === 29) {
      state.strike = false;
    } else if (code >= 30 && code <= 37) {
      state.fg = ANSI_16[code - 30];
    } else if (code === 39) {
      state.fg = undefined;
    } else if (code >= 40 && code <= 47) {
      state.bg = ANSI_16[code - 40];
    } else if (code === 49) {
      state.bg = undefined;
    } else if (code >= 90 && code <= 97) {
      state.fg = ANSI_16[code - 90 + 8];
    } else if (code >= 100 && code <= 107) {
      state.bg = ANSI_16[code - 100 + 8];
    } else if (code === 38 || code === 48) {
      const isFg = code === 38;
      const mode = Number.parseInt(tokens[i + 1] ?? "", 10);
      if (mode === 5 && i + 2 < tokens.length) {
        const c = color256(Number.parseInt(tokens[i + 2], 10));
        if (c) {
          if (isFg) state.fg = c;
          else state.bg = c;
        }
        i += 2;
      } else if (mode === 2 && i + 4 < tokens.length) {
        const r = clampByte(Number.parseInt(tokens[i + 2], 10));
        const g = clampByte(Number.parseInt(tokens[i + 3], 10));
        const b = clampByte(Number.parseInt(tokens[i + 4], 10));
        const c = `rgb(${r}, ${g}, ${b})`;
        if (isFg) state.fg = c;
        else state.bg = c;
        i += 4;
      }
    }
  }
}

function stateToStyle(state: SgrState): CSSProperties | undefined {
  const fg = state.inverse ? (state.bg ?? "var(--background)") : state.fg;
  const bg = state.inverse ? (state.fg ?? "var(--foreground)") : state.bg;
  if (
    !fg &&
    !bg &&
    !state.bold &&
    !state.dim &&
    !state.italic &&
    !state.underline &&
    !state.hidden &&
    !state.strike
  ) {
    return undefined;
  }
  const style: CSSProperties = {};
  if (fg) style.color = fg;
  if (bg) style.backgroundColor = bg;
  if (state.bold) style.fontWeight = "bold";
  if (state.dim) style.opacity = 0.7;
  if (state.italic) style.fontStyle = "italic";
  if (state.hidden) style.visibility = "hidden";
  if (state.underline && state.strike) {
    style.textDecoration = "underline line-through";
  } else if (state.underline) {
    style.textDecoration = "underline";
  } else if (state.strike) {
    style.textDecoration = "line-through";
  }
  return style;
}

// 匹配 CSI（含 SGR）、OSC 及常见 2 字节 ESC 控制序列。
// biome-ignore lint/suspicious/noControlCharactersInRegex: 需要解析 ANSI ESC 控制序列
const ANSI_TOKEN_RE = /\x1b(?:\[([0-9:;?]*)([@-~])|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])/g;

export type AnsiProps = {
  children?: string;
  className?: string;
};

export function Ansi({ children, className }: AnsiProps) {
  const text = children ?? "";
  if (!text.includes("\x1b")) {
    return className ? <span className={className}>{text}</span> : text;
  }

  const state: SgrState = {
    bold: false,
    dim: false,
    italic: false,
    underline: false,
    inverse: false,
    hidden: false,
    strike: false,
  };
  const nodes: (string | ReactElement)[] = [];
  let cursor = 0;
  let key = 0;

  ANSI_TOKEN_RE.lastIndex = 0;
  for (let match = ANSI_TOKEN_RE.exec(text); match !== null; match = ANSI_TOKEN_RE.exec(text)) {
    if (match.index > cursor) {
      const chunk = text.slice(cursor, match.index);
      const style = stateToStyle(state);
      if (style) {
        nodes.push(
          <span key={key} style={style}>
            {chunk}
          </span>,
        );
        key += 1;
      } else {
        nodes.push(chunk);
      }
    }
    if (match[2] === "m") {
      applySgr(state, match[1] ?? "");
    }
    cursor = match.index + match[0].length;
  }

  if (cursor < text.length) {
    const tail = text.slice(cursor);
    const style = stateToStyle(state);
    if (style) {
      nodes.push(
        <span key={key} style={style}>
          {tail}
        </span>,
      );
    } else {
      nodes.push(tail);
    }
  }

  return className ? <span className={className}>{nodes}</span> : nodes;
}
