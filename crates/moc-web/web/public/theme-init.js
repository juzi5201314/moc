// 首帧前设好 .dark 与外观 CSS 变量，避免闪屏或字号/列宽跳变。权威来源是 core 的 web.toml；
// store/prefs.ts 把已生效的主题与外观镜像到 localStorage 供这里预读。
// 独立成文件是因为 CSP script-src 只放行自身来源，不豁免内联脚本。
(() => {
  const root = document.documentElement;
  const theme = localStorage.getItem("moc-web-theme") || "system";
  const dark =
    theme === "dark" || (theme === "system" && matchMedia("(prefers-color-scheme: dark)").matches);
  root.classList.toggle("dark", dark);

  try {
    const raw = JSON.parse(localStorage.getItem("moc-web-appearance") || "null");
    if (!raw || typeof raw !== "object") return;
    if (typeof raw.fontSize === "number" && Number.isFinite(raw.fontSize)) {
      const size = Math.min(20, Math.max(12, Math.round(raw.fontSize)));
      root.style.setProperty("--moc-font-size", `${size}px`);
      root.style.setProperty("--moc-font-scale", String(size / 14));
    }
    if (typeof raw.codeFontSize === "number" && Number.isFinite(raw.codeFontSize)) {
      const codeSize = Math.min(20, Math.max(11, Math.round(raw.codeFontSize)));
      root.style.setProperty("--moc-code-font-size", `${codeSize}px`);
    }
    if (raw.chatWidth === "wide") {
      root.style.setProperty("--moc-chat-max-width", "1024px");
    } else if (raw.chatWidth === "full") {
      root.style.setProperty("--moc-chat-max-width", "100%");
    } else if (raw.chatWidth === "standard") {
      root.style.setProperty("--moc-chat-max-width", "768px");
    }
  } catch {
    // 镜像损坏时回退到 CSS 默认值
  }
})();
