# 内嵌 Noto Sans SC

`noto-sans-sc.woff2` 由上游 `NotoSansSC-VariableFont_wght.ttf` 经 Google WOFF2 的 `woff2_compress` 转换生成，保留完整字符集与 100–900 可变字重，未做子集裁剪。

- 原始 TTF：17,711,448 字节
- WOFF2：7,763,532 字节
- WOFF2 SHA-256：`6526d6722dd79b968667ef48aeed5a7f976d352e6502588eb885aa8d3c6078de`
- 字体项目：[Noto Sans SC（Google Fonts）](https://fonts.google.com/noto/specimen/Noto+Sans+SC)
- 上游许可：[SIL Open Font License](https://github.com/google/fonts/blob/main/ofl/notosanssc/OFL.txt)
- 随应用分发的许可：`public/licenses/noto-sans-sc.txt`（运行时访问路径 `/licenses/noto-sans-sc.txt`）

Vite 将 CSS 与 TypeScript 中的资源引用打包为同一个带哈希的 WOFF2 文件，由 `crates/moc-web/build.rs` 嵌入二进制，完全离线加载（不依赖外部 CDN 或本机字体）。
