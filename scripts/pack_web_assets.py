"""并行打包 WebUI 静态产物为 moc-web 内嵌的 web_assets.bin 与 web_assets.rs。

用于在 CI 单次构建 Web 前端后复用产物，避免六个平台运行器重复安装 Node/pnpm 并
各自以 Brotli -11 压缩同一份前端资源。产物格式与 crates/moc-web/build.rs 完全一致。
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
import sys

# 已采用高熵压缩的格式再次 Brotli 收益近零，直接原样存入。
PRECOMPRESSED_EXTENSIONS = frozenset(
    {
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
    }
)
MIN_COMPRESS_BYTES = 1024


def fnv1a_64(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for byte in data:
        h ^= byte
        h = (h * 0x00000100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def should_compress(path: Path, raw_len: int) -> bool:
    return raw_len >= MIN_COMPRESS_BYTES and path.suffix.lower() not in PRECOMPRESSED_EXTENSIONS


def compress_one(item: tuple[str, Path, int]) -> tuple[str, bytes, int, int, bool]:
    url, path, level = item
    raw = path.read_bytes()
    etag = fnv1a_64(raw)
    if not should_compress(path, len(raw)):
        return url, raw, len(raw), etag, False
    # 传入标准 22 位窗口确保跨浏览器 HTTP Content-Encoding: br 兼容。
    proc = subprocess.run(
        ["brotli", f"-q", str(level), "--lgwin=22", "--stdout", str(path)],
        check=True,
        stdout=subprocess.PIPE,
    )
    compressed = proc.stdout
    if len(compressed) < len(raw):
        return url, compressed, len(raw), etag, True
    return url, raw, len(raw), etag, False


def pack(dist_dir: Path, out_dir: Path, level: int, jobs: int) -> None:
    if not dist_dir.is_dir():
        raise SystemExit(f"前端产物目录不存在：{dist_dir}")

    items: list[tuple[str, Path, int]] = []
    for path in dist_dir.rglob("*"):
        if not path.is_file():
            continue
        if path.suffix.lower() == ".map":
            continue
        rel = path.relative_to(dist_dir).as_posix()
        items.append((f"/{rel}", path, level))

    items.sort(key=lambda entry: entry[0])
    if not any(url == "/index.html" for url, _, _ in items):
        raise SystemExit(f"前端产物缺少 /index.html：{dist_dir}")

    with ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
        results = list(pool.map(compress_one, items))

    out_dir.mkdir(parents=True, exist_ok=True)
    packed = bytearray()
    lines = ["static ASSETS: &[Asset] = &[\n"]
    raw_total = 0
    for url, stored, raw_len, etag, encoded in results:
        offset = len(packed)
        packed.extend(stored)
        raw_total += raw_len
        encoded_str = "true" if encoded else "false"
        lines.append(
            f"Asset {{ path: {json.dumps(url, ensure_ascii=False)}, "
            f"offset: {offset}, stored_len: {len(stored)}, raw_len: {raw_len}, "
            f"etag: 0x{etag:016x}, compressed: {encoded_str} }},\n"
        )
    lines.append(
        '] ;\nstatic ARCHIVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/web_assets.bin"));\n'
    )

    (out_dir / "web_assets.bin").write_bytes(packed)
    (out_dir / "web_assets.rs").write_text("".join(lines), encoding="utf-8")
    print(
        f"已打包 {len(results)} 个 Web 资源："
        f"{raw_total / (1024 * 1024):.2f} MiB -> {len(packed) / (1024 * 1024):.2f} MiB (brotli -{level})",
        file=sys.stderr,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dist", type=Path, required=True, help="Vite 构建输出目录")
    parser.add_argument("--out", type=Path, required=True, help="预打包输出目录")
    parser.add_argument("--level", type=int, default=11, help="Brotli 压缩等级（默认 11）")
    parser.add_argument(
        "--jobs",
        type=int,
        default=os.cpu_count() or 4,
        help="并发压缩线程数（默认 CPU 核数）",
    )
    args = parser.parse_args()
    pack(args.dist, args.out, args.level, args.jobs)


if __name__ == "__main__":
    main()
