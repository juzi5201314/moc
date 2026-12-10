"""发布辅助：校验 SemVer、打包六个平台产物、完整上传后公开 GitHub Release。"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8")


PLATFORMS = {
    "linux-x86_64-musl": "x86_64-unknown-linux-musl",
    "linux-aarch64-musl": "aarch64-unknown-linux-musl",
    "macos-x86_64": "x86_64-apple-darwin",
    "macos-aarch64": "aarch64-apple-darwin",
    "windows-x86_64-msvc": "x86_64-pc-windows-msvc",
    "windows-aarch64-msvc": "aarch64-pc-windows-msvc",
}
SEMVER = re.compile(
    r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
)


def version_key(tag):
    """与 Rust semver 的 precedence 一致，构建元数据不参与版本排序。"""
    match = SEMVER.fullmatch(tag)
    if not match:
        raise ValueError(f"无效版本 tag：{tag}，需要 vMAJOR.MINOR.PATCH[-PRERELEASE]")
    numbers = tuple(int(value) for value in match.group(1, 2, 3))
    if any(value > 2**64 - 1 for value in numbers):
        raise ValueError(f"版本数字超出 SemVer 范围：{tag}")
    prerelease = match.group(4)
    identifiers = []
    if prerelease:
        for part in prerelease.split("."):
            if part.isdigit():
                if len(part) > 1 and part.startswith("0"):
                    raise ValueError(f"预发布数字不能含前导零：{tag}")
                identifiers.append((0, int(part)))
            else:
                identifiers.append((1, part))
    return (*numbers, prerelease is None, tuple(identifiers))


def asset_names(tag, platform):
    extension = ".exe" if platform.startswith("windows-") else ""
    base = f"moc-{tag}-{platform}"
    archive = ".zip" if extension else ".tar.gz"
    return base + extension, base + archive


def checksum(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def package(tag, platform, output):
    version_key(tag)
    binary = "moc.exe" if platform.startswith("windows-") else "moc"
    source = Path("target") / PLATFORMS[platform] / "release" / binary
    actual = subprocess.check_output([str(source.resolve()), "--version"], text=True).strip()
    if actual != f"moc {tag[1:]}":
        raise ValueError(f"产物版本不匹配：{actual}，期望 moc {tag[1:]}")
    output.mkdir(parents=True, exist_ok=True)
    raw, archive = (output / name for name in asset_names(tag, platform))
    shutil.copy2(source, raw)
    if platform.startswith("windows-"):
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as bundle:
            bundle.write(raw, binary)
    else:
        with tarfile.open(archive, "w:gz") as bundle:
            bundle.add(raw, arcname=binary)
    for path in (raw, archive):
        path.with_name(path.name + ".sha256").write_text(
            f"{checksum(path)}  {path.name}\n", encoding="ascii"
        )
    print(f"已验证并打包 {platform}：{tag}")


def verify_assets(tag, output):
    expected = set()
    for platform in PLATFORMS:
        for name in asset_names(tag, platform):
            expected.update((name, name + ".sha256"))
            path = output / name
            expected_checksum = f"{checksum(path)}  {name}"
            if path.with_name(name + ".sha256").read_text().strip() != expected_checksum:
                raise ValueError(f"发布附件校验失败：{name}")
    actual = {path.name for path in output.iterdir()}
    if actual != expected:
        raise ValueError(f"发布附件集合不完整：缺少 {expected - actual}，多出 {actual - expected}")
    return sorted(expected)


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True)


def publish(tag, output):
    key = version_key(tag)
    names = verify_assets(tag, output)
    # 一次遍历用于重跑检测及 Latest 选择；不依赖 API 的发布时间顺序。
    pages = json.loads(gh("api", "repos/{owner}/{repo}/releases?per_page=100", "--paginate", "--slurp"))
    releases = [release for page in pages for release in page]
    existing = next((release for release in releases if release["tag_name"] == tag), None)
    if existing and not existing["draft"]:
        if {asset["name"] for asset in existing["assets"]} != set(names):
            raise ValueError("该 Release 已公开但附件不完整，请检查发布状态；不覆盖公开产物")
        print(f"{tag} 已完整发布，保留现有附件")
        return
    latest = key[3]
    for release in releases:
        if release["draft"] or release["prerelease"]:
            continue
        try:
            other = version_key(release["tag_name"])
        except ValueError:
            continue
        if other[3] and other > key:
            latest = False
    if not existing:
        gh("release", "create", tag, "--draft", "--verify-tag", "--generate-notes", "--title", tag)
    gh("release", "upload", tag, *(str(output / name) for name in names), "--clobber")
    gh("release", "edit", tag, "--draft=false",
       f"--prerelease={str(not key[3]).lower()}", f"--latest={str(latest).lower()}")
    print(f"已发布 {tag}，预发布：{not key[3]}，Latest：{latest}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["validate", "package", "publish"])
    parser.add_argument("tag")
    parser.add_argument("--platform", choices=PLATFORMS)
    parser.add_argument("--output", type=Path, default=Path("dist"))
    args = parser.parse_args()
    key = version_key(args.tag)
    if args.action == "validate":
        sha = subprocess.check_output(
            ["git", "rev-parse", f"refs/tags/{args.tag}^{{commit}}"], text=True
        ).strip()
        values = {"tag": args.tag, "version": args.tag[1:], "sha": sha}
        if output := os.environ.get("GITHUB_OUTPUT"):
            with open(output, "a", encoding="utf-8") as stream:
                for name, value in values.items():
                    stream.write(f"{name}={value}\n")
        print(f"已校验 {args.tag}，提交 {sha}，预发布：{not key[3]}")
    elif args.action == "package":
        if not args.platform:
            parser.error("打包必须指定 --platform")
        package(args.tag, args.platform, args.output)
    else:
        publish(args.tag, args.output)


if __name__ == "__main__":
    main()
