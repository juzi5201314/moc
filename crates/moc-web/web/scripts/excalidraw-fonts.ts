// 生产包会压缩变量名。按字体文件绑定定位字形表，不能从任意数组跨语句匹配到某个 Unicode 区间。
export function pruneXiaolaiFontFaces(code: string): string {
  const files = code.matchAll(/\bvar\s+([\w$]+)\s*=\s*"\.\/fonts\/Xiaolai\/[^"]+\.woff2";/g);
  const names = new Set(Array.from(files, (match) => match[1]));
  if (!names.size) return code;

  // 仅清空 Xiaolai 的独立数组。保留变量声明，由打包器移除不再使用的文件路径。
  return code.replace(/\[\s*\{\s*uri:\s*([\w$]+)\s*,[^;[\]]*\]/g, (array, uri) =>
    names.has(uri) ? "[]" : array,
  );
}
