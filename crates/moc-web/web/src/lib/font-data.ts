// SVG 导出和远端沙盒共用字面下载，同一个资源只启动一次请求。
const FONT_DATA_MAX = 4;
const FONT_DATA_TTL_MS = 60_000;
const fontData = new Map<string, { task: Promise<string>; timer: ReturnType<typeof setTimeout> }>();

function readAsDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

export function fontDataUrl(url: string): Promise<string> {
  const existing = fontData.get(url);
  if (existing) {
    clearTimeout(existing.timer);
    existing.timer = setTimeout(() => fontData.delete(url), FONT_DATA_TTL_MS);
    return existing.task;
  }
  const task = fetch(url, { redirect: "error" }).then(async (response) => {
    if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
    return readAsDataUrl(await response.blob());
  });
  const timer = setTimeout(() => fontData.delete(url), FONT_DATA_TTL_MS);
  // 失败不缓存，下次复制重新取。
  task.catch(() => {
    clearTimeout(timer);
    fontData.delete(url);
  });
  fontData.set(url, { task, timer });
  while (fontData.size > FONT_DATA_MAX) {
    const oldestKey = fontData.keys().next().value;
    if (oldestKey === undefined) break;
    const oldest = fontData.get(oldestKey);
    if (oldest) clearTimeout(oldest.timer);
    fontData.delete(oldestKey);
  }
  return task;
}
