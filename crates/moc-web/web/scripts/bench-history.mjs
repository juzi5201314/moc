// 独立运行 node --experimental-strip-types scripts/bench-history.mjs。
// 使用生产窗口和缓存，合成变高的问答页，覆盖连续回看、反向滚动和跨区拖动。
// 只计本地定位、JSON 解码和缓存工作，网络、浏览器布局与 Core 读取耗时不在内。
import { ByteCache } from "../src/lib/byte-cache.ts";
import {
  FOREGROUND_BYTES,
  PageHeights,
  prefetchRange,
  TURNS_PER_PAGE,
} from "../src/lib/history-window.ts";

const viewport = 800;
const encoder = new TextEncoder();
const stride = 272 * TURNS_PER_PAGE;
const mib = (bytes) => (bytes / 1024 / 1024).toFixed(2);

function pageJson(index) {
  const entries = [];
  for (let i = 0; i < TURNS_PER_PAGE; i++) {
    const n = index * TURNS_PER_PAGE + i;
    for (const [role, text] of [
      ["User", `第 ${n} 轮，请检查变更并解释原因。`],
      [
        "Assistant",
        `## 第 ${n} 轮\n${"已检查模块，以下是具体的变更记录。\n".repeat(30 + (n % 60))}`,
      ],
    ]) {
      entries.push({ id: role + n, at_ms: n * 1000, message: { role, content: [{ Text: text }] } });
    }
  }
  return JSON.stringify({ kind: "turns", entries, chat: {} });
}

function run(turns) {
  const count = Math.ceil(turns / TURNS_PER_PAGE);
  const heights = new PageHeights(count, stride, stride);
  const cache = new ByteCache(FOREGROUND_BYTES);
  const samples = [];
  let misses = 0;
  let peak = 0;
  let maxDrift = 0;
  let half = 0;
  function visit(page, speed) {
    const original = heights.top(page) + 20;
    const { first, last } = prefetchRange(heights, original, viewport, speed, 120);
    let top = original;
    const start = performance.now();
    for (let i = first; i <= last; i++) {
      const key = String(i);
      if (!cache.get(key)) {
        const json = pageJson(i);
        cache.set(key, JSON.parse(json), 2 * (encoder.encode(json).length + key.length) + 256);
        misses++;
      }
      if (Math.abs(i - page) <= 1) {
        top += heights.adjustAbove(i, 580 + ((i * 127) % 1900), top);
      }
    }
    samples.push(performance.now() - start);
    maxDrift = Math.max(maxDrift, Math.abs(top - heights.top(page) - 20));
    if (samples.length % 32 === 1) peak = Math.max(peak, process.memoryUsage().heapUsed);
  }
  for (let i = count - 1; i >= 0; i--) {
    visit(i, -5);
    if (i === Math.floor(count / 2)) half = cache.bytes;
  }
  for (let i = 0; i < Math.min(count, 100); i++) visit(i, 3);
  for (const f of [0.9, 0.1, 0.5, 0.95]) visit(Math.floor(f * count), 0);
  const first = samples[0];
  samples.sort((a, b) => a - b);
  console.log({
    轮数: turns,
    窗口更新次数: samples.length,
    解码页数: misses,
    首窗口毫秒: first.toFixed(3),
    窗口P95毫秒: samples[Math.floor(samples.length * 0.95)].toFixed(3),
    中途缓存MiB: mib(half),
    结束缓存MiB: mib(cache.bytes),
    进程堆采样峰值MiB: mib(peak),
    最大锚点误差像素: maxDrift,
  });
}

for (const turns of [1000, 10000]) run(turns);
