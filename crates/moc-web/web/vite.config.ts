import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative, resolve } from "node:path";
import { fileURLToPath, URL } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import type { Plugin } from "vite";
import { defineConfig } from "vitest/config";

// 保留全部 33 个现代 @codemirror/lang-* 语言，以及开发常用传统模式；
// 过滤 COBOL/Brainfuck/MUMPS/TiddlyWiki 等 60+ 冷门旧模式，避免打包与内嵌体积膨胀。
const KEPT_CM_LEGACY_MODES = new Set([
  "clike",
  "clojure",
  "cmake",
  "diff",
  "dockerfile",
  "erlang",
  "groovy",
  "haskell",
  "http",
  "julia",
  "lua",
  "mllike",
  "nginx",
  "perl",
  "powershell",
  "properties",
  "protobuf",
  "r",
  "ruby",
  "scheme",
  "shell",
  "stex",
  "swift",
  "toml",
  "verilog",
  "vhdl",
]);

function pruneCodeMirrorLegacyModes(): Plugin {
  const entryRe = /\/\*@__PURE__\*\/LanguageDescription\.of\(\{[\s\S]*?\n\s*\}\),?\s*/g;
  const legacyImportRe = /@codemirror\/legacy-modes\/mode\/([^'"]+)/;
  return {
    name: "moc-prune-codemirror-legacy-modes",
    enforce: "pre",
    transform(code, id) {
      if (!id.includes("@codemirror/language-data") || !id.endsWith("index.js")) return null;
      const transformed = code.replace(entryRe, (block) => {
        const match = legacyImportRe.exec(block);
        if (!match) return block;
        return KEPT_CM_LEGACY_MODES.has(match[1]) ? block : "";
      });
      return transformed === code ? null : { code: transformed, map: null };
    },
  };
}

// Excalidraw 仅保留 en / zh-CN 语言包、移除 1.78 MB WASM 字体子集化与 12 MB Xiaolai 中文字体，
// 并将剩余拉丁字体托管到同源 `/excalidraw-assets/fonts/`，彻底满足零外链严格 CSP 并控制单二进制体积。
const EXCALIDRAW_EMPTY_LOCALE_ID = "\0moc-excalidraw-empty-locale";
const EXCALIDRAW_SUBSET_SHARED_ID = "\0moc-excalidraw-subset-shared";
const EXCALIDRAW_SUBSET_WORKER_ID = "\0moc-excalidraw-subset-worker";
const EXCALIDRAW_KEPT_LOCALE_PREFIXES = ["en-", "zh-CN-", "percentages-"];
// Xiaolai 由 moc 内嵌 Noto Sans SC 替代；Assistant 已通过 Excalidraw index.css 自动打进 assets/。
const EXCALIDRAW_SKIP_FONT_FAMILIES = new Set(["Xiaolai", "Assistant"]);
const EXCALIDRAW_FONTS_DIR = fileURLToPath(
  new URL("./node_modules/@excalidraw/excalidraw/dist/prod/fonts", import.meta.url),
);

const EXCALIDRAW_SUBSET_SHARED_STUB = `
export const Commands = { Subset: "SUBSET" };
export const toBase64 = async (ab) => {
  const bytes = new Uint8Array(ab);
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return "data:font/woff2;base64," + btoa(bin);
};
export const subsetToBinary = async (ab) => ab;
export const subsetToBase64 = async (ab) => toBase64(ab);
`;

const EXCALIDRAW_SUBSET_WORKER_STUB = `export const WorkerUrl = undefined;\n`;

function collectExcalidrawFonts(root: string): { relPath: string; fullPath: string }[] {
  if (!existsSync(root)) return [];
  const results: { relPath: string; fullPath: string }[] = [];
  for (const family of readdirSync(root)) {
    if (EXCALIDRAW_SKIP_FONT_FAMILIES.has(family)) continue;
    const familyDir = join(root, family);
    if (!statSync(familyDir).isDirectory()) continue;
    for (const file of readdirSync(familyDir)) {
      if (!file.endsWith(".woff2")) continue;
      const fullPath = join(familyDir, file);
      if (!statSync(fullPath).isFile()) continue;
      results.push({
        relPath: relative(root, fullPath).replaceAll("\\", "/"),
        fullPath,
      });
    }
  }
  return results;
}

function pruneExcalidraw(): Plugin {
  const xiaolaiVarRe = /var [\w$]+\s*=\s*"\.\/fonts\/Xiaolai\/[^"]+\.woff2";\s*/g;
  const xiaolaiArrayRe = /var ([\w$]+)\s*=\s*\[\s*\{[\s\S]*?U\+f9b8-fa6d[\s\S]*?\}\s*\];/;
  const esmFallbackPushRe = /[\w$]+\.push\(new URL\([^,]+,\s*[\w$]+\.ASSETS_FALLBACK_URL\)\)/g;

  return {
    name: "moc-prune-excalidraw",
    enforce: "pre",
    resolveId(source, importer) {
      if (!importer?.includes("@excalidraw/excalidraw")) return null;
      if (/subset-shared\.chunk\.js$/.test(source)) return EXCALIDRAW_SUBSET_SHARED_ID;
      if (/subset-worker\.chunk\.js$/.test(source)) return EXCALIDRAW_SUBSET_WORKER_ID;
      const localeMatch = /\/locales\/([^/]+)\.js$/.exec(source);
      if (localeMatch) {
        const name = localeMatch[1];
        if (!EXCALIDRAW_KEPT_LOCALE_PREFIXES.some((prefix) => name.startsWith(prefix))) {
          return EXCALIDRAW_EMPTY_LOCALE_ID;
        }
      }
      return null;
    },
    load(id) {
      if (id === EXCALIDRAW_EMPTY_LOCALE_ID) return "export default {};";
      if (id === EXCALIDRAW_SUBSET_SHARED_ID) return EXCALIDRAW_SUBSET_SHARED_STUB;
      if (id === EXCALIDRAW_SUBSET_WORKER_ID) return EXCALIDRAW_SUBSET_WORKER_STUB;
      return null;
    },
    transform(code, id) {
      if (!id.includes("@excalidraw/excalidraw/dist/") || !id.endsWith(".js")) return null;
      let next = code;
      if (next.includes("Xiaolai-Regular-")) {
        next = next.replace(xiaolaiVarRe, "").replace(xiaolaiArrayRe, "var $1=[];");
      }
      if (next.includes("ASSETS_FALLBACK_URL")) {
        next = next.replace(esmFallbackPushRe, "void 0");
      }
      return next === code ? null : { code: next, map: null };
    },
    configureServer(server) {
      const prefix = "/excalidraw-assets/fonts/";
      server.middlewares.use((req, res, next) => {
        const urlPath = req.url?.split("?")[0];
        if (!urlPath?.startsWith(prefix)) return next();
        const rel = decodeURIComponent(urlPath.slice(prefix.length));
        if (!rel || rel.includes("..") || rel.startsWith("Xiaolai/")) {
          res.statusCode = 404;
          res.end();
          return;
        }
        const full = resolve(EXCALIDRAW_FONTS_DIR, rel);
        if (!full.startsWith(EXCALIDRAW_FONTS_DIR) || !existsSync(full)) {
          res.statusCode = 404;
          res.end();
          return;
        }
        res.setHeader("Content-Type", "font/woff2");
        res.setHeader("Cache-Control", "public, max-age=31536000, immutable");
        res.end(readFileSync(full));
      });
    },
    generateBundle() {
      for (const font of collectExcalidrawFonts(EXCALIDRAW_FONTS_DIR)) {
        this.emitFile({
          type: "asset",
          fileName: `excalidraw-assets/fonts/${font.relPath}`,
          source: readFileSync(font.fullPath),
        });
      }
    },
  };
}

const DOM_TESTS = [
  "src/**/*.dom.test.{ts,tsx}",
  "src/store/**/*.test.{ts,tsx}",
  "src/lib/plan-annotation.test.ts",
  "src/lib/slash.test.ts",
  "src/protocol/rpc.test.ts",
  "src/components/ai-elements/svg-figure.test.ts",
];

// 字符串形式的代理会改写 Host，导致工作台拒绝与开发页 Origin 不匹配的请求。
const workbench = { target: "http://127.0.0.1:7432", changeOrigin: false };
const workbenchWs = { ...workbench, ws: true };

// 开发：一个终端 `moc web --token dev`，另一个 `pnpm dev`，
// 打开 http://localhost:5173/?token=dev；/ws 代理到 moc web。
export default defineConfig({
  base: "/",
  plugins: [pruneCodeMirrorLegacyModes(), pruneExcalidraw(), react(), tailwindcss()],
  resolve: {
    alias: {
      "@": fileURLToPath(new URL("./src", import.meta.url)),
    },
  },
  build: {
    // cargo 构建时 build.rs 经 MOC_WEB_OUT_DIR 指向 OUT_DIR，产物不落进源码树。
    outDir: process.env.MOC_WEB_OUT_DIR ?? "dist",
    assetsDir: "assets",
    emptyOutDir: true,
    // 产物会被压进二进制分发；sourcemap 占 dist 的三分之二且只对 `pnpm dev` 有用。
    sourcemap: false,
    rolldownOptions: {
      output: {
        // 使用 Rolldown 原生 codeSplitting 替代已弃用的 manualChunks / advancedChunks：
        // - react-vendor / ui-vendor 稳定框架与基础 UI 分包，业务改动不破坏浏览器长缓存
        // - codemirror / streamdown 按需功能分包，排除 CSS、动态语言包与 math/katex，避免渗入首屏
        // - 合并零散小分包（图标/共享模块），减少首屏 modulepreload 数量
        codeSplitting: {
          minSize: 20_000,
          groups: [
            {
              name: "react-vendor",
              test: /[\\/]node_modules[\\/](?:react|react-dom|scheduler)[\\/]/,
              priority: 50,
            },
            {
              name: "radix-vendor",
              test: /[\\/]node_modules[\\/](?:radix-ui|@radix-ui|@floating-ui)[\\/]/,
              priority: 40,
            },
            {
              name: "lucide-icons",
              test: /[\\/]node_modules[\\/]lucide-react[\\/]/,
              priority: 35,
            },
            {
              name: "codemirror",
              test: (id) =>
                /[\\/]node_modules[\\/](?:@codemirror[\\/](?:commands|language|state|view)|@lezer[\\/](?:common|highlight|lr)|style-mod|w3c-keyname|crelt)[\\/]/.test(
                  id,
                ),
              includeDependenciesRecursively: false,
              priority: 30,
            },
            {
              name: "streamdown",
              test: (id) =>
                !id.endsWith(".css") &&
                /[\\/]node_modules[\\/](?:streamdown|@streamdown[\\/]cjk|parse5|marked|entities|remend|micromark|mdast|hast|unist|remark|rehype|unified|vfile|property-information|space-separated-tokens|comma-separated-tokens|decode-named-character-reference|character-entities|bail|trough|zwitch|ccount|escape-string-regexp|markdown-table|longest-streak|trim-lines|is-plain-obj|devlop|web-namespaces)[\\/]/.test(
                  id,
                ),
              includeDependenciesRecursively: false,
              priority: 30,
            },
          ],
        },
      },
    },
  },
  server: {
    proxy: {
      "/ws": workbenchWs,
      "/pty": workbenchWs,
      "/updates": workbenchWs,
      "/remote": workbenchWs,
      "/browser/": workbenchWs,
      "/auth": workbench,
      "/commands.json": workbench,
      "/features.json": workbench,
      "/doctor.json": workbench,
      "/reports.json": workbench,
      "/procstats.json": workbench,
      "/fs/raw": workbench,
      "/uploads": workbench,
      "/widget-host": workbench,
      "/image-playground/api": workbench,
    },
  },
  test: {
    // 仅对带 DOM/窗口依赖的测试启用 jsdom，避免纯逻辑测试重复创建 jsdom。
    globals: true,
    setupFiles: ["src/test/setup-i18n.ts"],
    projects: [
      {
        extends: true,
        test: {
          name: "node",
          environment: "node",
          include: ["src/**/*.test.{ts,tsx}"],
          exclude: DOM_TESTS,
        },
      },
      {
        extends: true,
        test: {
          name: "dom",
          environment: "jsdom",
          include: DOM_TESTS,
        },
      },
    ],
  },
});
