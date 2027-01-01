#!/usr/bin/env python3
"""moc 发布辅助：最小预检、版本候选、提交汇总、中文说明回写与发布验收。"""

import argparse
from collections import defaultdict
import json
from pathlib import Path
import re
import subprocess
import sys
import time
import tomllib
from urllib.request import Request, urlopen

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


# 安装脚本与自更新固定读取这个仓库；不能把 fork 的发布当作上游发布。
UPSTREAM = "juzi5201314/moc"


def parse_github_repo(*, push: bool = False) -> str | None:
    flags = ["--push", "--all"] if push else []
    res = run_cmd(["git", "remote", "get-url", *flags, "origin"], check=False)
    if res.returncode != 0:
        return None
    match = re.fullmatch(
        r"(?:https://|(?:ssh://)?git@)github\.com[:/]([^/\s]+/[^/\s]+?)(?:\.git)?/?",
        res.stdout.strip(), re.IGNORECASE,
    )
    return match.group(1).lower() if match else None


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
    existing = {repo_release.version_key(tag) for tag in tags}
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
        try:
            if repo_release.version_key(item) not in existing and item not in result:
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
    )
    if not res.stdout.strip():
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
    status = run_cmd([
        "git", "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none",
    ]).stdout.splitlines()
    if status:
        print(f"工作区存在 {len(status)} 项未提交变更；先处理这些变更，再重新预检。")
        for line in status[:15]:
            print(f"- {line}")
        return 2

    blockers: list[str] = []
    warnings: list[str] = []
    branch = run_cmd(["git", "rev-parse", "--abbrev-ref", "HEAD"]).stdout.strip()
    if branch == "HEAD":
        print("当前处于 detached HEAD，请切回拟发布分支后再发布。", file=sys.stderr)
        return 2
    if branch != "master":
        warnings.append(f"当前分支为 `{branch}`，常规发布应在 `master` 分支进行。")

    head_sha = run_cmd(["git", "rev-parse", "HEAD"]).stdout.strip()
    head_short = head_sha[:8]
    head_subject = run_cmd(["git", "log", "-1", "--format=%s", "HEAD"]).stdout.strip()
    repo = parse_github_repo()
    if repo != UPSTREAM or parse_github_repo(push=True) != UPSTREAM:
        blockers.append(f"origin 的拉取和推送地址都必须指向 GitHub 上游 {UPSTREAM}。")
    elif args.no_fetch:
        blockers.append("离线预检仅供分析；发布前必须去掉 --no-fetch，确认远端状态。")
    else:
        refspec = f"refs/heads/{branch}:refs/remotes/origin/{branch}"
        fetch_res = run_cmd(["git", "fetch", "--tags", "origin", refspec], check=False)
        if fetch_res.returncode != 0:
            blockers.append(f"无法同步远端分支和 tag：{fetch_res.stderr.strip()}")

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
                    f"本地 `{branch}` 领先 `{upstream_ref}` {ahead} 个提交；版本确认时需说明这些提交将随发布一起推送。"
                )
    else:
        blockers.append(f"无法确认远端分支 `{upstream_ref}`，请先确认发布分支与远端配置。")

    if not args.no_fetch and not blockers:
        gh_repo = run_cmd([
            "gh", "repo", "view", "--json", "nameWithOwner,viewerPermission",
        ])
        info = json.loads(gh_repo.stdout)
        if info["nameWithOwner"].lower() != UPSTREAM or info["viewerPermission"] not in {"WRITE", "MAINTAIN", "ADMIN"}:
            blockers.append(f"gh 未指向 {UPSTREAM} 或没有写权限，请检查默认仓库与 gh auth status。")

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
            if target_tag in tags or (not blockers and remote_tag_commit_sha(target_tag)):
                blockers.append(f"tag `{target_tag}` 已存在，不可覆盖；如需补发请改用 `inspect`。")
            elif any(repo_release.version_key(tag) == target_key for tag in tags):
                blockers.append(f"已有与 `{target_tag}` 优先级相同的版本；自更新忽略构建元数据。")
            elif not blockers and fetch_release(target_tag):
                blockers.append(f"GitHub 已有 `{target_tag}` 的 Release 或草稿，请先检查。")
            is_stable = target_key[3]
            if is_stable:
                will_be_latest = latest_stable is None or target_key > repo_release.version_key(latest_stable)
                channel_desc = f"正式版，{'将更新 GitHub Latest' if will_be_latest else '不覆盖更高的既有 Latest'}"
            else:
                channel_desc = "预发布版，prerelease=true，不更新 GitHub Latest"
            if latest_tag and target_key < repo_release.version_key(latest_tag):
                warnings.append(f"目标版本 `{target_tag}` 低于当前最高 tag `{latest_tag}`，请确认是否为旧分支补发。")

    base_tag = args.base if args.base else find_base_tag(tags, target_tag if target_key else None)
    base_valid = not args.base or (args.base in tags and is_ancestor(f"refs/tags/{args.base}"))
    if not base_valid:
        blockers.append(f"指定的基准 tag `{args.base}` 不存在或不是 HEAD 的祖先。")

    commits = collect_commits(base_tag, "HEAD") if base_valid else []
    grouped = group_commits(commits)

    print("# 发布预检摘要\n")
    print(f"- **仓库**：`{repo or REPO_ROOT.name}`")
    print(f"- **分支 / HEAD**：`{branch}` @ `{head_sha}` — {head_subject}")
    if upstream_ok and ahead is not None and behind is not None:
        remote_head = run_cmd(["git", "rev-parse", upstream_ref]).stdout.strip()
        print(f"- **远端同步**：相对 `{upstream_ref}` @ `{remote_head}` ahead={ahead}, behind={behind}")
    print("- **工作区**：干净")
    manifest = REPO_ROOT / "crates/moc-cli/Cargo.toml"
    cargo_version = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["version"]
    print(f"- **本地产品版本**：moc-cli `{cargo_version}`；选定版本后同步 Cargo.toml 与 Cargo.lock")
    print(f"- **当前最新 tag**：`{latest_tag or '无'}`（最新稳定版：`{latest_stable or '无'}`）")
    print(f"- **机械递增候选**：{', '.join(f'`{v}`' for v in suggestions)}（最终建议需结合提交正文与当前实现）")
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


def find_release_runs(tag: str, tag_sha: str | None, limit: int = 20) -> list[dict]:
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
    expected_title = f"发布 {tag}"
    matched = []
    for run in runs:
        if run.get("event") == "workflow_dispatch" and run.get("displayTitle") == expected_title:
            matched.append(run)
        elif run.get("headBranch") == tag and (not tag_sha or run.get("headSha") == tag_sha):
            matched.append(run)
    return matched


def fetch_releases() -> list[dict]:
    """按 scripts/release.py 同口径分页查询，稳定支持草稿与已公开 Release。"""
    res = run_cmd(
        ["gh", "api", "repos/{owner}/{repo}/releases?per_page=100", "--paginate", "--slurp"],
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(res.stderr.strip() or f"gh api 退出码 {res.returncode}")
    pages = json.loads(res.stdout)
    return [item for page in pages for item in page]


def fetch_release(tag: str) -> dict | None:
    return repo_release.find_release(tag, fetch_releases())


def fetch_latest_release_tag() -> str | None:
    res = run_cmd(
        ["gh", "api", "repos/{owner}/{repo}/releases/latest", "--jq", ".tag_name"],
        check=False,
    )
    if res.returncode != 0:
        if "HTTP 404" in res.stderr:
            return None
        raise RuntimeError(res.stderr.strip() or "无法查询 GitHub Latest")
    return res.stdout.strip() or None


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


def verify_release_metadata(
    tag: str, release: dict, releases: list[dict], latest: str | None, notes: str,
) -> list[str]:
    """只判断发布数据；构建结论由 agent 核对本次 release.yml 运行。"""
    issues = []
    expected = {
        name
        for platform in repo_release.PLATFORMS
        for name in repo_release.platform_asset_names(tag, platform)
    }
    assets = {asset["name"]: asset for asset in release.get("assets", [])}
    missing = sorted(expected - assets.keys())
    extra = sorted(assets.keys() - expected)
    if missing:
        issues.append(f"缺少附件：{', '.join(missing)}")
    if extra:
        issues.append(f"存在矩阵外附件：{', '.join(extra)}")
    for name in sorted(expected & assets.keys()):
        asset = assets[name]
        if asset.get("state") != "uploaded" or asset.get("size", 0) <= 0:
            issues.append(f"附件尚未上传完成或内容为空：{name}")
    if release.get("draft") is not False:
        issues.append("Release 仍为草稿")
    if release.get("prerelease") != (not repo_release.version_key(tag)[3]):
        issues.append("Release 预发布标记与版本号不一致")
    body = (release.get("body") or "").replace("\r\n", "\n").strip()
    if not re.search(r"[\u4e00-\u9fff]", notes) or body != notes.strip():
        issues.append("缺少中文 changelog 或 Release 正文与发布提交不一致")
    if repo_release.release_is_latest(tag, releases):
        if latest != tag:
            issues.append(f"GitHub Latest 应为 {tag}，当前为 {latest or '无'}")
    elif latest == tag:
        issues.append(f"预发布或旧版本 {tag} 不应覆盖 Latest")
    return issues


def cmd_verify(args: argparse.Namespace) -> int:
    repo_release.version_key(args.tag)
    local_sha = local_tag_commit_sha(args.tag)
    remote_sha = remote_tag_commit_sha(args.tag)
    if local_sha != args.sha or remote_sha != args.sha:
        print("本地 tag、远端 tag 与已确认的发布提交不一致；停止验收。", file=sys.stderr)
        return 1

    manifest = tomllib.loads(run_cmd(["git", "show", f"{args.sha}:crates/moc-cli/Cargo.toml"]).stdout)
    lock = tomllib.loads(run_cmd(["git", "show", f"{args.sha}:Cargo.lock"]).stdout)
    locked = [package["version"] for package in lock["package"] if package["name"] == "moc-cli"]
    if manifest["package"]["version"] != args.tag[1:] or locked != [args.tag[1:]]:
        print("发布提交中的 moc-cli Cargo.toml、Cargo.lock 与 tag 版本不一致。", file=sys.stderr)
        return 1

    releases = fetch_releases()
    release = repo_release.find_release(args.tag, releases)
    if not release:
        print(f"Release 尚不存在：{args.tag}", file=sys.stderr)
        return 1
    notes = run_cmd(["git", "show", f"{args.sha}:docs/releases/{args.tag}.md"]).stdout
    latest = fetch_latest_release_tag()
    issues = verify_release_metadata(args.tag, release, releases, latest, notes)
    if issues:
        for issue in issues:
            print(f"- {issue}", file=sys.stderr)
        return 1

    # 仅请求小体积脚本，不安装程序；大附件的版本与哈希已由发布构建验证。
    for name in ("install", "install.ps1"):
        expected = subprocess.check_output(["git", "show", f"{args.sha}:distribution/{name}"], cwd=REPO_ROOT)
        request = Request(f"https://moc.harnes.si/{name}", headers={"User-Agent": "moc-release-check"})
        with urlopen(request, timeout=20) as response:
            actual = response.read()
        if actual != expected:
            print(f"线上 /{name} 与发布提交不一致；请检查安装入口部署。", file=sys.stderr)
            return 1
        print(f"- 线上 /{name} 可达，内容与发布提交一致")

    print(f"- Release、版本和安装入口验收通过：{release['html_url']}")
    print(f"- {len(repo_release.PLATFORMS)} 个平台共 {len(release['assets'])} 个附件齐全；GitHub Latest：{latest or '无'}")
    print("- 各平台的自更新二进制和校验文件均已发布，客户端按通道选版。")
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
    p_notes.add_argument("--timeout", type=int, default=45, help="本轮等待草稿 Release 出现的秒数；超时后可继续执行")
    p_notes.add_argument("--interval", type=int, default=4, help="轮询间隔秒数")
    p_notes.add_argument("--no-wait", action="store_true", help="不等待，直接编辑已有 Release")

    p_inspect = sub.add_parser("inspect", help="诊断已有 tag 的附件完整度与失败补发方案")
    p_inspect.add_argument("tag", help="已有发布 tag")

    p_verify = sub.add_parser("verify", help="验收版本、Release 附件、中文说明、Latest 与线上安装入口")
    p_verify.add_argument("tag", help="已完成发布构建的 tag")
    p_verify.add_argument("--sha", required=True, help="推送前记录的发布提交完整 SHA")

    args = parser.parse_args()
    try:
        if args.command == "preflight":
            return cmd_preflight(args)
        if args.command == "publish-notes":
            return cmd_publish_notes(args)
        if args.command == "verify":
            return cmd_verify(args)
        return cmd_inspect(args)
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as err:
        detail = err.stderr if isinstance(err, subprocess.CalledProcessError) else str(err)
        print(f"发布检查失败：{detail}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
