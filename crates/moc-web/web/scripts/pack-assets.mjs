// 并行打包 WebUI 静态产物为 moc-web 内嵌的 web_assets.bin 与 web_assets.rs。
// 仅使用 Node.js >= 22 内置标准库（node:fs、node:path、node:zlib、node:os），
// 输出格式与 scripts/pack_web_assets.py 及 crates/moc-web/src/assets.rs 逐字段一致。

import { mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { extname, join, relative, sep } from "node:path";
import { brotliCompress, constants } from "node:zlib";

const RELEASE_QUALITY = 11;
const BROTLI_LG_WINDOW = 22;
const MIN_COMPRESS_BYTES = 1024;

// 已高熵压缩的媒体/字体/归档格式：二次 Brotli 压缩几乎零收益却白耗 CPU。
const PRECOMPRESSED_EXTENSIONS = new Set([
  ".avif",
  ".br",
  ".gif",
  ".gz",
  ".ico",
  ".jpeg",
  ".jpg",
  ".mp3",
  ".mp4",
  ".ogg",
  ".png",
  ".webm",
  ".webp",
  ".woff2",
  ".zst",
]);

// 纯文本 Web 资源扩展名：启用 Brotli UTF-8 文本模式进一步提升压缩率。
const TEXT_EXTENSIONS = new Set([
  ".css",
  ".html",
  ".js",
  ".json",
  ".mjs",
  ".svg",
  ".txt",
  ".webmanifest",
  ".xml",
]);

function fnv1a64Hex(bytes) {
  let lo = 0x84222325;
  let hi = 0xcbf29ce4;
  for (let i = 0; i < bytes.length; i += 1) {
    lo = (lo ^ bytes[i]) >>> 0;
    // 0x0000_0100_0000_01b3 = 0x100 * 2^32 + 0x1b3；
    // lo * 0x1b3 <= 0xffffffff * 0x1b3 < 2^53，在双精度浮点下完全精确。
    const prodLo = lo * 0x1b3;
    const carry = Math.floor(prodLo / 0x100000000);
    hi = (Math.imul(hi, 0x1b3) + Math.imul(lo, 0x100) + carry) >>> 0;
    lo = prodLo >>> 0;
  }
  return `0x${hi.toString(16).padStart(8, "0")}${lo.toString(16).padStart(8, "0")}`;
}

function shouldCompress(filePath, rawLen) {
  return (
    rawLen >= MIN_COMPRESS_BYTES && !PRECOMPRESSED_EXTENSIONS.has(extname(filePath).toLowerCase())
  );
}

function isTextAsset(filePath) {
  return TEXT_EXTENSIONS.has(extname(filePath).toLowerCase());
}

function compressBrotli(filePath, raw) {
  const params = {
    [constants.BROTLI_PARAM_QUALITY]: RELEASE_QUALITY,
    [constants.BROTLI_PARAM_LGWIN]: BROTLI_LG_WINDOW,
    [constants.BROTLI_PARAM_SIZE_HINT]: raw.length,
  };
  if (isTextAsset(filePath)) {
    params[constants.BROTLI_PARAM_MODE] = constants.BROTLI_MODE_TEXT;
  }
  return new Promise((resolve, reject) => {
    brotliCompress(raw, { params }, (error, result) => {
      if (error) {
        reject(error);
      } else {
        resolve(result);
      }
    });
  });
}

function collectFiles(dir, files) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const fullPath = join(dir, entry.name);
    if (entry.isDirectory()) {
      collectFiles(fullPath, files);
    } else if (entry.isFile()) {
      files.push(fullPath);
    }
  }
}

function parseArgs(argv) {
  let distDir = null;
  let outDir = null;
  let compress = true;
  let jobs = Math.max(1, availableParallelism());

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--dist") {
      distDir = argv[++i];
    } else if (arg === "--out") {
      outDir = argv[++i];
    } else if (arg === "--compress") {
      compress = true;
    } else if (arg === "--no-compress") {
      compress = false;
    } else if (arg === "--jobs") {
      const parsed = Number.parseInt(argv[++i], 10);
      if (!Number.isFinite(parsed) || parsed < 1) {
        throw new Error(`无效的 --jobs 参数：${argv[i]}`);
      }
      jobs = parsed;
    } else {
      throw new Error(`未知参数：${arg}`);
    }
  }

  if (!distDir || !outDir) {
    throw new Error(
      "用法：node pack-assets.mjs --dist <目录> --out <目录> [--compress|--no-compress] [--jobs N]",
    );
  }
  return { distDir, outDir, compress, jobs };
}

async function main() {
  const { distDir, outDir, compress, jobs } = parseArgs(process.argv.slice(2));
  if (!statSync(distDir, { throwIfNoEntry: false })?.isDirectory()) {
    throw new Error(`前端产物目录不存在：${distDir}`);
  }

  const files = [];
  collectFiles(distDir, files);

  const items = [];
  for (const filePath of files) {
    if (extname(filePath).toLowerCase() === ".map") {
      continue;
    }
    const rel = relative(distDir, filePath).split(sep).join("/");
    items.push({ url: `/${rel}`, filePath });
  }

  // 按标准码点字典序排序，与 Rust str::cmp 和运行时二分查找保持一致。
  items.sort((a, b) => (a.url < b.url ? -1 : a.url > b.url ? 1 : 0));
  if (!items.some((item) => item.url === "/index.html")) {
    throw new Error(`前端产物缺少 /index.html：${distDir}`);
  }

  const results = new Array(items.length);
  const workerCount = Math.min(jobs, Math.max(1, items.length));
  let nextIndex = 0;

  async function worker() {
    while (true) {
      const index = nextIndex;
      nextIndex += 1;
      if (index >= items.length) {
        return;
      }
      const { url, filePath } = items[index];
      const raw = readFileSync(filePath);
      const etagHex = fnv1a64Hex(raw);
      let stored = raw;
      let encoded = false;
      if (compress && shouldCompress(filePath, raw.length)) {
        const compressed = await compressBrotli(filePath, raw);
        if (compressed.length < raw.length) {
          stored = compressed;
          encoded = true;
        }
      }
      results[index] = { url, stored, rawLen: raw.length, etagHex, encoded };
    }
  }

  await Promise.all(Array.from({ length: workerCount }, () => worker()));

  mkdirSync(outDir, { recursive: true });
  const chunks = [];
  const lines = ["static ASSETS: &[Asset] = &[\n"];
  let offset = 0;
  for (const { url, stored, rawLen, etagHex, encoded } of results) {
    chunks.push(stored);
    lines.push(
      `Asset { path: ${JSON.stringify(url)}, offset: ${offset}, stored_len: ${stored.length}, raw_len: ${rawLen}, etag: ${etagHex}, compressed: ${encoded} },\n`,
    );
    offset += stored.length;
  }
  lines.push(
    '] ;\nstatic ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/web_assets.bin"));\n',
  );

  writeFileSync(join(outDir, "web_assets.bin"), Buffer.concat(chunks));
  writeFileSync(join(outDir, "web_assets.rs"), lines.join(""), "utf8");
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
