import AnsiModule from "ansi-to-react";

// ansi-to-react 是带 __esModule 的 CJS 包：Vite 8 默认导入为 module.exports，
// 组件位于 .default；Vitest SSR 则直接返回组件。统一解包，避免日志页把对象当组件渲染。
const ansiExports = AnsiModule as unknown as { default?: typeof AnsiModule };
export const Ansi = ansiExports.default ?? AnsiModule;
