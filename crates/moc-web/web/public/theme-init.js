// 首帧前设好 .dark、外观 CSS 变量与已启用上传字体的 @font-face，避免闪屏或字体/字号/列宽跳变。
// 权威来源是 core 的 web.toml；lib/theme.ts 与 store/prefs.ts 把已生效外观镜像到 localStorage 供这里预读。
// 独立成文件是因为 CSP script-src 只放行自身来源，不豁免内联脚本。
(() => {
  const root = document.documentElement;
  const theme = localStorage.getItem("moc-web-theme") || "system";
  const dark =
    theme === "dark" || (theme === "system" && matchMedia("(prefers-color-scheme: dark)").matches);
  root.classList.toggle("dark", dark);
  const themeColor = document.querySelector('meta[name="theme-color"]');
  if (themeColor) themeColor.setAttribute("content", dark ? "#0f0f0f" : "#ededed");

  const language = localStorage.getItem("moc-web-language");
  const chinese =
    language === "zh" || (language !== "en" && navigator.language.toLowerCase().startsWith("zh"));
  root.lang = chinese ? "zh-CN" : "en";
  root.dataset.defaultFont =
    chinese && !navigator.platform.startsWith("Mac") ? "noto-sans-sc" : "system";

  const safeFontCss = (value) =>
    typeof value === "string" && value.trim() && !/[;{}<>\r\n\0]/.test(value);

  const cssFormat = (fmt) => {
    if (fmt === "woff2") return "woff2";
    if (fmt === "woff") return "woff";
    if (fmt === "ttf") return "truetype";
    if (fmt === "otf") return "opentype";
    return null;
  };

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
    if (Array.isArray(raw.uploadedFaces) && raw.uploadedFaces.length > 0) {
      const rules = [];
      for (const face of raw.uploadedFaces.slice(0, 24)) {
        if (!face || typeof face !== "object") continue;
        const id = typeof face.id === "string" ? face.id : "";
        const fileId = typeof face.fileId === "string" ? face.fileId : id;
        const fmt = cssFormat(face.format);
        if (!/^[0-9a-f]{32}$/.test(id) || !/^[0-9a-f]{32}$/.test(fileId) || !fmt) continue;
        const style = face.style === "italic" ? "italic" : "normal";
        const weight =
          typeof face.weight === "string" && /^\d{1,4}(?:\s+\d{1,4})?$/.test(face.weight.trim())
            ? `font-weight:${face.weight.trim()};`
            : "";
        rules.push(
          `@font-face{font-family:"moc-user-font-${id}";font-style:${style};${weight}font-display:swap;src:url("/fonts/file/${fileId}") format("${fmt}");}`,
        );
      }
      if (rules.length > 0 && document.head) {
        const style = document.createElement("style");
        style.id = "moc-uploaded-fonts";
        style.textContent = rules.join("\n");
        document.head.appendChild(style);
      }
    }
    // Auto 每次按当前语言和设备计算；手动选择直接使用已解析的首帧镜像。
    if (raw.fontFamily !== "" && safeFontCss(raw.fontSans)) {
      root.style.setProperty("--moc-font-sans", raw.fontSans.trim());
    }
    if (safeFontCss(raw.fontMono)) {
      root.style.setProperty("--moc-font-mono", raw.fontMono.trim());
    }
  } catch {
    // 镜像损坏时回退到 CSS 默认值
  }
})();
