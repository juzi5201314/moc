#!/usr/bin/env python3
"""moc 一键发布辅助脚本：最小预检、版本递推、提交汇总、Release Notes 回写与补发诊断。"""

import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import subprocess
import sys
import time

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8")


def find_repo_root() -> Path:
    try:
        top = subprocess.check_output(
            ["git", "rev-parse", "--show-toplevel"], text=True, stderr=subprocess.DEVNULL
        ).strip()
        return Path(top)
    except (subprocess.CalledProcessError, FileNotFoundError):
        return Path(__file__).resolve().parents[4]


REPO_ROOT = find_repo_root()
sys.path.insert(0, str(REPO_ROOT / "scripts"))
import release as repo_release  # noqa: E402


COMMIT_RE = re.compile(r"^([a-zA-Z]+)(?:\(([^)]+)\))?(!)?:\s*(.+)$")
GROUP_ORDER = [
    ("feat", "新功能"),
    ("fix", "问题修复"),
    ("perf", "性能优化"),
    ("refactor", "重构与体验优化"),
    ("docs", "文档"),
    ("other", "构建与维护"),
]
TYPE_TO_GROUP = {
    "feat": "feat",
    "fix": "fix",
    "perf": "perf",
    "refactor": "refactor",
    "style": "refactor",
    "docs": "docs",
}


def run_cmd(args: list[str], *, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        args,
        cwd=REPO_ROOT,
        text=True,
        capture_output=True,
        check=check,
    )


def parse_github_repo() -> str | None:
    res = run_cmd(["git", "remote", "get-url", "origin"], check=False)
    if res.returncode != 0:
        return None
    url = res.stdout.strip()
    match = re.search(r"github\.com[:/]([^/]+/[^/]+?)(?:\.git)?$", url)
    return match.group(1) if match else None


def list_semver_tags() -> list[str]:
    res = run_cmd(["git", "tag", "--list"], check=True)
    valid: list[str] = []
    for raw in res.stdout.splitlines():
        tag = raw.strip()
        if not tag:
            continue
        try:
            repo_release.version_key(tag)
            valid.append(tag)
        except ValueError:
            continue
    valid.sort(key=repo_release.version_key)
    return valid


def suggest_next_versions(tags: list[str]) -> list[str]:
    existing = set(tags)
    if not tags:
        candidates = ["v0.1.0-beta.1", "v0.1.0"]
    else:
        latest = tags[-1]
        match = repo_release.SEMVER.fullmatch(latest)
        assert match is not None
        major, minor, patch = (int(v) for v in match.group(1, 2, 3))
        prerelease = match.group(4)
        candidates = []
        if prerelease is None:
            candidates.extend(
                [
                    f"v{major}.{minor}.{patch + 1}",
                    f"v{major}.{minor + 1}.0",
                    f"v{major}.{minor + 1}.0-beta.1",
                ]
            )
        else:
            parts = prerelease.split(".")
            if parts[-1].isdigit():
                next_pre = ".".join([*parts[:-1], str(int(parts[-1]) + 1)])
            else:
                next_pre = f"{prerelease}.1"
            candidates.append(f"v{major}.{minor}.{patch}-{next_pre}")
            if not prerelease.startswith("rc.") and prerelease != "rc":
                candidates.append(f"v{major}.{minor}.{patch}-rc.1")
            candidates.append(f"v{major}.{minor}.{patch}")

    result: list[str] = []
    for item in candidates:
        if item in existing or item in result:
            continue
        try:
            repo_release.version_key(item)
            result.append(item)
        except ValueError:
            continue
    return result


def is_ancestor(ancestor: str, descendant: str = "HEAD") -> bool:
    res = run_cmd(["git", "merge-base", "--is-ancestor", ancestor, descendant], check=False)
    return res.returncode == 0


def find_base_tag(tags: list[str], target_tag: str | None) -> str | None:
    target_key = repo_release.version_key(target_tag) if target_tag else None
    for tag in reversed(tags):
        if target_key is not None and repo_release.version_key(tag) >= target_key:
            continue
        if is_ancestor(tag, "HEAD"):
            return tag
    return None


def remote_tag_commit_sha(tag: str) -> str | None:
    res = run_cmd(
        ["git", "ls-remote", "--tags", "origin", f"refs/tags/{tag}", f"refs/tags/{tag}^{{}}"],
        check=False,
    )
    if res.returncode != 0 or not res.stdout.strip():
        return None
    peeled: str | None = None
    direct: str | None = None
    for line in res.stdout.splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        sha, ref = parts[0], parts[1]
        if ref.endswith("^{}"):
            peeled = sha
        else:
            direct = sha
    return peeled or direct


def local_tag_commit_sha(tag: str) -> str | None:
    res = run_cmd(["git", "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}"], check=False)
    return res.stdout.strip() if res.returncode == 0 else None


def collect_commits(base_tag: str | None, head_ref: str = "HEAD") -> list[tuple[str, str]]:
    rev_range = f"{base_tag}..{head_ref}" if base_tag else head_ref
    res = run_cmd(["git", "log", "--no-merges", "--format=%h\x1f%s", rev_range], check=True)
    rows = [tuple(line.split("\x1f", 1)) for line in res.stdout.splitlines() if "\x1f" in line]
    if not rows:
        res = run_cmd(["git", "log", "--format=%h\x1f%s", rev_range], check=True)
        rows = [tuple(line.split("\x1f", 1)) for line in res.stdout.splitlines() if "\x1f" in line]
    return rows


def group_commits(commits: list[tuple[str, str]]) -> dict[str, list[str]]:
    grouped: dict[str, list[str]] = defaultdict(list)
    for sha, subject in commits:
        match = COMMIT_RE.match(subject)
        if match:
            ctype = match.group(1).lower()
            scope = match.group(2)
            breaking = " [BREAKING]" if match.group(3) else ""
            desc = match.group(4).strip()
            bucket = TYPE_TO_GROUP.get(ctype, "other")
            prefix = f"`{scope}`: " if scope else ""
            grouped[bucket].append(f"- {prefix}{desc}{breaking} (`{sha}`)")
        else:
            grouped["other"].append(f"- {subject} (`{sha}`)")
    return grouped


def cmd_preflight(args: argparse.Namespace) -> int:
    blockers: list[str] = []
    warnings: list[str] = []

    branch = run_cmd(["git", "rev-parse", "--abbrev-ref", "HEAD"]).stdout.strip()
    head_sha = run_cmd(["git", "rev-parse", "HEAD"]).stdout.strip()
    head_short = head_sha[:8]
    head_subject = run_cmd(["git", "log", "-1", "--format=%s", "HEAD"]).stdout.strip()

    if branch != "master":
        warnings.append(f"当前分支为 `{branch}`，常规发布应在 `master` 分支进行。")

    status = run_cmd(["git", "status", "--porcelain"]).stdout.splitlines()
    if status:
        blockers.append(f"工作区存在 {len(status)} 项未提交变更，请先提交或清理后再打 tag。")

    if not args.no_fetch:
        fetch_res = run_cmd(["git", "fetch", "--tags", "origin"], check=False)
        if fetch_res.returncode != 0:
            warnings.append(f"`git fetch --tags origin` 失败：{fetch_res.stderr.strip() or '网络不可用'}")

    ahead = behind = None
    upstream_ref = f"origin/{branch}"
    upstream_ok = run_cmd(["git", "rev-parse", "--verify", "--quiet", upstream_ref], check=False).returncode == 0
    if upstream_ok:
        counts = run_cmd(["git", "rev-list", "--left-right", "--count", f"{upstream_ref}...HEAD"]).stdout.split()
        if len(counts) == 2:
            behind, ahead = int(counts[0]), int(counts[1])
            if behind > 0:
                blockers.append(
                    f"本地 `{branch}` 落后 `{upstream_ref}` {behind} 个提交（ahead={ahead}），请先同步后再发布。"
                )
            elif ahead > 0:
                warnings.append(
                    f"本地 `{branch}` 领先 `{upstream_ref}` {ahead} 个提交；确认后需先 `git push origin {branch}` 再推 tag。"
                )
    else:
        warnings.append(f"远端不存在分支 `{upstream_ref}`。")

    gh_auth = run_cmd(["gh", "auth", "status"], check=False)
    if gh_auth.returncode != 0:
        blockers.append("`gh` 未登录或不可用，无法回写 GitHub Release Notes（请先执行 `gh auth login`）。")

    tags = list_semver_tags()
    latest_tag = tags[-1] if tags else None
    stable_tags = [t for t in tags if repo_release.version_key(t)[3]]
    latest_stable = stable_tags[-1] if stable_tags else None
    suggestions = suggest_next_versions(tags)

    target_tag = args.tag
    target_key = None
    channel_desc = None
    if target_tag:
        try:
            target_key = repo_release.version_key(target_tag)
        except ValueError as err:
            blockers.append(str(err))
        else:
            local_sha = local_tag_commit_sha(target_tag)
            remote_sha = None if args.no_fetch else remote_tag_commit_sha(target_tag)
            if local_sha or remote_sha:
                remote_desc = "未查远端" if args.no_fetch else (remote_sha[:8] if remote_sha else "无")
                blockers.append(
                    f"tag `{target_tag}` 已存在（local={local_sha[:8] if local_sha else '无'}, "
                    f"remote={remote_desc}）；已发布 tag 不可覆盖，如需补发请改用 `inspect`。"
                )
            is_stable = target_key[3]
            if is_stable:
                will_be_latest = latest_stable is None or target_key > repo_release.version_key(latest_stable)
                channel_desc = f"正式版，{'将更新 GitHub Latest' if will_be_latest else '不覆盖更高的既有 Latest'}"
            else:
                channel_desc = "预发布版，prerelease=true，不更新 GitHub Latest"
            if latest_tag and target_key < repo_release.version_key(latest_tag):
                warnings.append(f"目标版本 `{target_tag}` 低于当前最高 tag `{latest_tag}`，请确认是否为旧分支补发。")

    base_tag = args.base if args.base else find_base_tag(tags, target_tag if target_key else None)
    if args.base and not local_tag_commit_sha(args.base):
        blockers.append(f"指定的基准 tag `{args.base}` 不存在。")

    commits = collect_commits(base_tag, "HEAD") if not (args.base and not local_tag_commit_sha(args.base)) else []
    grouped = group_commits(commits)
    repo = parse_github_repo()

    print("# 发布预检摘要\n")
    print(f"- **仓库**：`{repo or REPO_ROOT.name}`")
    print(f"- **分支 / HEAD**：`{branch}` @ `{head_short}` — {head_subject}")
    if upstream_ok and ahead is not None and behind is not None:
        print(f"- **远端同步**：相对 `{upstream_ref}` ahead={ahead}, behind={behind}")
    print(f"- **工作区**：{'干净' if not status else f'有 {len(status)} 项未提交变更'}")
    if status:
        for line in status[:15]:
            print(f"  - `{line}`")
        if len(status) > 15:
            print(f"  - ...（其余 {len(status) - 15} 项省略）")
    print(f"- **当前最新 tag**：`{latest_tag or '无'}`（最新稳定版：`{latest_stable or '无'}`）")
    print(f"- **建议下一版本**：{', '.join(f'`{v}`' for v in suggestions)}")
    if target_tag:
        print(f"- **目标版本**：`{target_tag}`（{channel_desc or '格式非法'}）")
    print(f"- **变更对比基线**：`{base_tag or '初始提交'}` → `HEAD`（共 {len(commits)} 条提交）")
    if repo and base_tag:
        compare_target = target_tag if target_key is not None else head_short
        print(f"- **Compare 链接**：https://github.com/{repo}/compare/{base_tag}...{compare_target}")

    if blockers:
        print("\n## 阻塞项（必须先解决）")
        for item in blockers:
            print(f"- {item}")

    if warnings:
        print("\n## 注意事项")
        for item in warnings:
            print(f"- {item}")

    print("\n## 变更提交明细（供提炼中文 Release Notes）")
    if not commits:
        print("- 无新增提交。")
    else:
        for key, title in GROUP_ORDER:
            items = grouped.get(key)
            if not items:
                continue
            print(f"\n### {title} ({len(items)})")
            for item in items:
                print(item)

    return 2 if blockers else 0


def find_release_runs(tag: str, tag_sha: str | None, limit: int = 15) -> list[dict]:
    res = run_cmd(
        [
            "gh",
            "run",
            "list",
            "--workflow",
            "release.yml",
            "--limit",
            str(limit),
            "--json",
            "databaseId,displayTitle,headBranch,headSha,status,conclusion,url,createdAt,event",
        ],
        check=False,
    )
    if res.returncode != 0 or not res.stdout.strip():
        return []
    runs = json.loads(res.stdout)
    matched = []
    for run in runs:
        if (
            run.get("headBranch") == tag
            or tag in (run.get("displayTitle") or "")
            or (tag_sha and run.get("headSha") == tag_sha)
        ):
            matched.append(run)
    return matched


def fetch_release(tag: str) -> dict | None:
    """按 scripts/release.py 同口径分页查询，稳定支持草稿与已公开 Release。"""
    res = run_cmd(
        ["gh", "api", "repos/{owner}/{repo}/releases?per_page=100", "--paginate", "--slurp"],
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(res.stderr.strip() or f"gh api 退出码 {res.returncode}")
    pages = json.loads(res.stdout)
    releases = [item for page in pages for item in page]
    return repo_release.find_release(tag, releases)


def fetch_latest_release_tag() -> str | None:
    res = run_cmd(
        ["gh", "api", "repos/{owner}/{repo}/releases/latest", "--jq", ".tag_name"],
        check=False,
    )
    return res.stdout.strip() if res.returncode == 0 and res.stdout.strip() else None


def cmd_publish_notes(args: argparse.Namespace) -> int:
    repo_release.version_key(args.tag)
    notes_path = Path(args.notes_file)
    if not notes_path.is_file() or not notes_path.read_text(encoding="utf-8").strip():
        print(f"Release Notes 文件不存在或为空：{notes_path}", file=sys.stderr)
        return 1

    deadline = time.monotonic() + (0 if args.no_wait else max(0, args.timeout))
    release_info = None
    attempt = 0
    while True:
        attempt += 1
        try:
            release_info = fetch_release(args.tag)
        except RuntimeError as err:
            print(f"查询 GitHub Release 失败：{err}", file=sys.stderr)
            return 1
        if release_info:
            break
        if args.no_wait or time.monotonic() >= deadline:
            break
        time.sleep(max(1, args.interval))

    tag_sha = local_tag_commit_sha(args.tag) or remote_tag_commit_sha(args.tag)
    runs = find_release_runs(args.tag, tag_sha, limit=10)

    if not release_info:
        print(
            f"等待超时（尝试 {attempt} 次）：GitHub 尚未为 `{args.tag}` 创建 Release（可能 Actions `prepare` 仍在排队）。",
            file=sys.stderr,
        )
        if runs:
            print(f"最新工作流：{runs[0]['url']}（status={runs[0]['status']}）", file=sys.stderr)
        print(
            f"稍后可补执行：python3 .agents/skills/release/scripts/release_tool.py publish-notes {args.tag} --notes-file {notes_path}",
            file=sys.stderr,
        )
        return 1

    edit = run_cmd(["gh", "release", "edit", args.tag, "--notes-file", str(notes_path)], check=False)
    if edit.returncode != 0:
        print(f"更新 Release Notes 失败：{edit.stderr.strip()}", file=sys.stderr)
        return 1

    state = "草稿" if release_info.get("draft") else "已公开"
    channel = "预发布" if release_info.get("prerelease") else "正式版"
    print(f"已将中文 Release Notes 写回 `{args.tag}`（{state} / {channel}）")
    print(f"- **Release**：{release_info.get('html_url')}")
    if runs:
        print(f"- **Actions**：{runs[0]['url']}（status={runs[0]['status']}, conclusion={runs[0]['conclusion'] or 'running'}）")
    return 0


def cmd_inspect(args: argparse.Namespace) -> int:
    repo_release.version_key(args.tag)
    local_sha = local_tag_commit_sha(args.tag)
    remote_sha = remote_tag_commit_sha(args.tag)

    print(f"# 发布状态诊断：`{args.tag}`\n")
    print(f"- **本地 tag SHA**：`{local_sha[:8] if local_sha else '不存在'}`")
    print(f"- **远端 tag SHA**：`{remote_sha[:8] if remote_sha else '不存在'}`")
    if local_sha and remote_sha and local_sha != remote_sha:
        print("- **告警**：本地与远端 tag 指向不一致，请勿覆盖已发布远端 tag！")

    try:
        release_info = fetch_release(args.tag)
    except RuntimeError as err:
        print(f"- **GitHub Release**：查询失败（{err}）", file=sys.stderr)
        return 1

    missing_platforms: list[str] = []
    if not release_info:
        print("- **GitHub Release**：不存在（尚未创建或 `prepare` 失败）")
    else:
        assets = {item["name"] for item in release_info.get("assets", [])}
        expected_all = {
            name
            for platform in repo_release.PLATFORMS
            for name in repo_release.platform_asset_names(args.tag, platform)
        }
        is_latest = fetch_latest_release_tag() == args.tag
        print(f"- **GitHub Release**：{release_info['html_url']}")
        print(
            f"- **状态**：draft={release_info['draft']}, prerelease={release_info['prerelease']}, "
            f"latest={is_latest}"
        )
        print(f"- **附件数**：当前 {len(assets)} 个（当前矩阵期望 {len(expected_all)} 个）")

        print("\n## 平台附件核对")
        for platform in repo_release.PLATFORMS:
            expected = repo_release.platform_asset_names(args.tag, platform)
            missing = sorted(expected - assets)
            if not missing:
                print(f"- `{platform}`：完整（4/4）")
            else:
                missing_platforms.append(platform)
                print(f"- `{platform}`：缺失 {len(missing)}/4 — {', '.join(f'`{m}`' for m in missing)}")

        extra = sorted(assets - expected_all)
        if extra:
            print(f"- **其他/历史平台附件**：{len(extra)} 个（例如 `{extra[0]}` 等）")

    runs = find_release_runs(args.tag, remote_sha or local_sha, limit=15)
    print("\n## 关联 GitHub Actions 运行记录")
    if not runs:
        print("- 未找到关联的 `release.yml` 运行记录。")
    else:
        for run in runs[:5]:
            print(
                f"- Run `{run['databaseId']}` ({run['event']}): "
                f"status=`{run['status']}`, conclusion=`{run['conclusion'] or 'running'}` — {run['url']}"
            )
        latest_run = runs[0]
        jobs_res = run_cmd(
            ["gh", "run", "view", str(latest_run["databaseId"]), "--json", "jobs"],
            check=False,
        )
        if jobs_res.returncode == 0 and jobs_res.stdout.strip():
            jobs = json.loads(jobs_res.stdout).get("jobs", [])
            if jobs:
                print(f"\n### 最近一次 Run (`{latest_run['databaseId']}`) 各 Job 状态")
                for job in jobs:
                    print(
                        f"- {job['name']}：status=`{job['status']}`, "
                        f"conclusion=`{job['conclusion'] or 'running'}`"
                    )

    print("\n## 推荐操作")
    if not remote_sha:
        print(f"- 远端尚无 tag `{args.tag}`，若需全新发布请先运行 `preflight --tag {args.tag}`。")
    else:
        if runs and runs[0].get("conclusion") in {"failure", "cancelled", "timed_out"}:
            print(f"- 仅重跑失败任务（最快）：`gh run rerun {runs[0]['databaseId']} --failed`")
        if missing_platforms or not release_info or release_info.get("draft"):
            print(
                f"- 从 `master` 手动触发补发（只补缺失附件，同时写入默认分支缓存）："
                f"`gh workflow run release.yml --ref master -f tag={args.tag}`"
            )
        if release_info and not missing_platforms and not release_info.get("draft"):
            print("- 全部平台附件均已齐全且已公开，无需补发。")
        if release_info:
            print(
                f"- 如需补写/更新中文 Release Notes："
                f"`python3 .agents/skills/release/scripts/release_tool.py publish-notes {args.tag} --notes-file <path> --no-wait`"
            )

    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_pre = sub.add_parser("preflight", help="执行最小预检、建议版本号并汇总变更提交")
    p_pre.add_argument("--tag", help="计划发布的目标 tag（如 v0.1.0-beta.4）")
    p_pre.add_argument("--base", help="手动指定变更对比的基准 tag")
    p_pre.add_argument("--no-fetch", action="store_true", help="跳过 git fetch 与远端 tag 查询")

    p_notes = sub.add_parser("publish-notes", help="等待 Release 就绪并将中文 Release Notes 写回 GitHub")
    p_notes.add_argument("tag", help="已推送的发布 tag")
    p_notes.add_argument("--notes-file", required=True, help="Release Notes Markdown 文件路径")
    p_notes.add_argument("--timeout", type=int, default=120, help="等待草稿 Release 出现的超时秒数")
    p_notes.add_argument("--interval", type=int, default=4, help="轮询间隔秒数")
    p_notes.add_argument("--no-wait", action="store_true", help="不等待，直接编辑已有 Release")

    p_inspect = sub.add_parser("inspect", help="诊断已有 tag 的附件完整度与失败补发方案")
    p_inspect.add_argument("tag", help="已有发布 tag")

    args = parser.parse_args()
    if args.command == "preflight":
        return cmd_preflight(args)
    if args.command == "publish-notes":
        return cmd_publish_notes(args)
    return cmd_inspect(args)


if __name__ == "__main__":
    raise SystemExit(main())
