// 主包依赖边界静态回归守卫：防止重型编辑器、Markdown 解析栈、Widget 卡片、
// 检查面板标签与 cmdk 弹层通过顶层静态导入重新回流首屏主包。

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SRC_DIR = fileURLToPath(new URL(".", import.meta.url));

/** 提取文件中所有顶层静态值导入的模块路径（排除 `import type` 与动态 `import()`）。 */
function collectStaticValueImports(relPath: string): string[] {
  const source = readFileSync(path.join(SRC_DIR, relPath), "utf8");
  const specifiers: string[] = [];
  const staticImportRe = /^import\s+(?!type\b)[\s\S]*?\s+from\s+["']([^"']+)["'];?/gm;
  for (const match of source.matchAll(staticImportRe)) {
    specifiers.push(match[1]);
  }
  return specifiers;
}

describe("WebUI 首屏分包与懒加载边界守卫", () => {
  it("main.tsx 不静态导入 App，鉴权前不提前拉取完整应用", () => {
    const imports = collectStaticValueImports("main.tsx");
    expect(imports).not.toContain("./App");
  });

  it("App.tsx 不静态导入 ChatThread、SubagentComposer 或删除确认弹窗", () => {
    const imports = collectStaticValueImports("App.tsx");
    expect(imports).not.toContain("@/components/chat/chat-thread");
    expect(imports).not.toContain("@/components/panels/subagent-composer");
    expect(imports).not.toContain("@/components/dialogs/delete-session-dialog");
    expect(imports).not.toContain("@/components/dialogs/delete-workspace-dialog");
  });

  it("composer-bar.tsx 不静态导入 ComposerEditor、AskTray 或 @codemirror/* 运行时", () => {
    const imports = collectStaticValueImports("components/chat/composer-bar.tsx");
    expect(imports).not.toContain("./composer-editor");
    expect(imports).not.toContain("./ask-panel");
    expect(imports.filter((s) => s.startsWith("@codemirror/") || s.startsWith("@lezer/"))).toEqual(
      [],
    );
  });

  it("session-status-popover.tsx 不静态导入 inspector-tabs，避免绕过 InspectorPanel 懒加载", () => {
    const imports = collectStaticValueImports("components/chat/session-status-popover.tsx");
    expect(imports).not.toContain("@/components/panels/inspector-tabs");
  });

  it("chat-thread.tsx 与 message.tsx 不静态导入 widget-card", () => {
    expect(collectStaticValueImports("components/chat/chat-thread.tsx")).not.toContain(
      "@/components/ai-elements/widget-card",
    );
    expect(collectStaticValueImports("components/ai-elements/message.tsx")).not.toContain(
      "./widget-card",
    );
  });

  it("model-select-popover.tsx 与 git-branch-picker.tsx 不静态导入 ui/command（cmdk）", () => {
    for (const file of [
      "components/chat/model-select-popover.tsx",
      "components/chat/git-branch-picker.tsx",
    ]) {
      const imports = collectStaticValueImports(file);
      expect(imports).not.toContain("@/components/ui/command");
      expect(imports).not.toContain("cmdk");
    }
  });
});
