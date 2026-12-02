# 内嵌 Noto Sans SC

`noto-sans-sc.woff2` 由用户提供的 `NotoSansSC-VariableFont_wght.ttf` 使用 Google WOFF2 的 `woff2_compress` 转换，保留完整字符集与 100–900 可变字重，未做子集裁剪。

- 原始 TTF：17,711,448 字节。
- WOFF2：7,763,532 字节。
- WOFF2 SHA-256：`6526d6722dd79b968667ef48aeed5a7f976d352e6502588eb885aa8d3c6078de`。
- 字体项目：https://fonts.google.com/noto/specimen/Noto+Sans+SC 。
- 上游许可：https://github.com/google/fonts/blob/main/ofl/notosanssc/OFL.txt 。
- 随应用分发的许可：`public/licenses/noto-sans-sc.txt`，运行时可访问 `/licenses/noto-sans-sc.txt`。

Vite 从 CSS 与 TypeScript 的资源引用生成同一个带哈希的 WOFF2 文件，随后由 `moc-web/build.rs` 嵌入二进制。字体不使用外部 CDN，也不通过 `local()` 匹配本机版本。
