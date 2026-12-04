// 设计系统静态防回流守卫：确保 DESIGN.md 封禁的旧 shadcn 描边、阴影、聚焦蓝环与任意像素字号不会再次混入组件层。

import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const COMPONENTS_DIR = fileURLToPath(new URL("./components", import.meta.url));

function collectTsxFiles(dir: string): string[] {
  const result: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      result.push(...collectTsxFiles(full));
    } else if (entry.name.endsWith(".tsx") && !entry.name.includes(".test.")) {
      result.push(full);
    }
  }
  return result;
}

const BANNED_RULES: { name: string; pattern: RegExp }[] = [
  {
    name: '禁止描边变体 variant="outline"（请改用 secondary / ghost）',
    pattern: /\bvariant\s*=\s*["']outline["']/,
  },
  {
    name: "禁止旧表单边框类 border-input（请使用无框柔灰填底）",
    pattern: /\bborder-input\b/,
  },
  {
    name: "禁止聚焦外圈与边框跳变（违反 DESIGN.md「静态的形」）",
    pattern:
      /\b(?:focus(?:-visible)?|focus-within):(?:ring(?:-[\w/[\]-]+)?|border-ring|outline-brand)\b|\bring-1\s+ring-ring\b/,
  },
  {
    name: "禁止默认 shadcn 阴影 shadow-xs/sm/md/lg/xl（浮层统一走 --elevation-popover / --elevation-dialog）",
    pattern: /(?:^|[\s"'`])shadow-(?:xs|sm|md|lg|xl)\b/,
  },
  {
    name: "禁止任意像素字号 text-[Npx]（请使用 DESIGN.md 字号阶梯）",
    pattern: /\btext-\[\d+(?:\.\d+)?px\]/,
  },
  {
    name: "禁止已移除的 --elevation-composer(-inset) 独立白卡投影",
    pattern: /--elevation-composer(?:-inset)?\b/,
  },
];

describe("WebUI design system guardrails", () => {
  it("所有组件均不残留已封禁的旧 shadcn 描边、阴影、聚焦蓝环或任意像素字号", () => {
    const violations: string[] = [];
    for (const file of collectTsxFiles(COMPONENTS_DIR)) {
      const rel = path.relative(COMPONENTS_DIR, file);
      const lines = readFileSync(file, "utf8").split("\n");
      for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        for (const rule of BANNED_RULES) {
          if (rule.pattern.test(line)) {
            violations.push(`${rel}:${i + 1} [${rule.name}] -> ${line.trim()}`);
          }
        }
      }
    }
    expect(violations).toEqual([]);
  });
});
