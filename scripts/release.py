"""发布辅助：校验 SemVer、打包平台附件并增量公开 GitHub Release。"""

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
    "macos-x86_64": "x86_64-apple-darwin",
    "macos-aarch64": "aarch64-apple-darwin",
    "windows-x86_64-msvc": "x86_64-pc-windows-msvc",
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


def package(tag, platform, output, profile="release"):
    version_key(tag)
    binary = "moc.exe" if platform.startswith("windows-") else "moc"
    source = Path("target") / PLATFORMS[platform] / profile / binary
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


def platform_asset_names(tag, platform):
    expected = set()
    for name in asset_names(tag, platform):
        expected.update((name, name + ".sha256"))
    return expected


def verify_platform_assets(tag, platform, output):
    expected = platform_asset_names(tag, platform)
    for name in asset_names(tag, platform):
        path = output / name
        checksum_path = output / (name + ".sha256")
        if not path.is_file() or not checksum_path.is_file():
            raise ValueError(f"平台附件不完整：{name}")
        if checksum_path.read_text().strip() != f"{checksum(path)}  {name}":
            raise ValueError(f"发布附件校验失败：{name}")
    actual = {path.name for path in output.iterdir()}
    if actual != expected:
        raise ValueError(f"平台附件集合不匹配：缺少 {expected - actual}，多出 {actual - expected}")
    return sorted(expected)


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True)


def list_releases():
    pages = json.loads(gh("api", "repos/{owner}/{repo}/releases?per_page=100", "--paginate", "--slurp"))
    return [release for page in pages for release in page]


def find_release(tag, releases):
    return next((release for release in releases if release["tag_name"] == tag), None)


def prepare(tag):
    version_key(tag)
    if find_release(tag, list_releases()):
        print(f"{tag} 的 Release 已存在")
        return
    gh("release", "create", tag, "--draft", "--verify-tag", "--generate-notes", "--title", tag)
    print(f"已准备 {tag} 草稿 Release")


def is_complete_release(release):
    tag = release["tag_name"]
    # 比较 Latest 时允许历史版本含有已退出默认构建矩阵的平台附件。
    return {asset["name"] for asset in release.get("assets", [])} >= {
        name for platform in PLATFORMS for name in platform_asset_names(tag, platform)
    }


def release_is_latest(tag, releases):
    key = version_key(tag)
    for release in releases:
        if release["tag_name"] == tag or release["draft"] or release["prerelease"]:
            continue
        if not is_complete_release(release):
            continue
        try:
            if version_key(release["tag_name"]) > key:
                return False
        except ValueError:
            continue
    return key[3]


def publish_platform(tag, platform, output):
    key = version_key(tag)
    names = verify_platform_assets(tag, platform, output)
    releases = list_releases()
    existing = find_release(tag, releases)
    if not existing:
        raise ValueError(f"{tag} 尚未准备 Release 草稿")

    remote = {asset["name"] for asset in existing.get("assets", [])}
    missing = names if existing["draft"] else [name for name in names if name not in remote]
    if missing:
        command = ["release", "upload", tag, *(str(output / name) for name in missing)]
        if existing["draft"]:
            command.append("--clobber")
        gh(*command)
    if existing["draft"]:
        gh("release", "edit", tag, "--draft=false", f"--prerelease={str(not key[3]).lower()}", "--latest=false")
    print(f"已公开 {tag} 的 {platform} 附件")


def finalize(tag):
    key = version_key(tag)
    releases = list_releases()
    existing = find_release(tag, releases)
    if not existing or existing["draft"]:
        raise ValueError(f"{tag} 尚未公开")
    expected = {name for platform in PLATFORMS for name in platform_asset_names(tag, platform)}
    actual = {asset["name"] for asset in existing.get("assets", [])}
    if actual != expected:
        raise ValueError(f"发布附件集合不完整：缺少 {expected - actual}，多出 {actual - expected}")
    latest = release_is_latest(tag, releases)
    gh("release", "edit", tag, "--draft=false", f"--prerelease={str(not key[3]).lower()}", f"--latest={str(latest).lower()}")
    print(f"{tag} 全部平台附件齐全；预发布：{not key[3]}，Latest：{latest}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["validate", "package", "prepare", "publish-platform", "finalize"])
    parser.add_argument("tag")
    parser.add_argument("--platform", choices=PLATFORMS)
    parser.add_argument("--profile", default="release", help="Cargo 构建档位目录名（默认 release，如 dist）")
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
        package(args.tag, args.platform, args.output, args.profile)
    elif args.action == "prepare":
        prepare(args.tag)
    elif args.action == "publish-platform":
        if not args.platform:
            parser.error("发布必须指定 --platform")
        publish_platform(args.tag, args.platform, args.output)
    else:
        finalize(args.tag)


if __name__ == "__main__":
    main()
