#!/usr/bin/env python3
"""扫描代码库中的自然语言污染（AI slop），涵盖文档、UI/多语言文案与代码注释。"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from collections import Counter, defaultdict
from dataclasses import asdict, dataclass
from pathlib import Path

SKIP_DIRS = {
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".turbo",
    ".cache",
    ".codegraph",
    ".wrangler",
    ".zcode",
    ".freebuff",
    ".venv",
    "__pycache__",
}

SKIP_FILE_SUFFIXES = (".gen.ts", ".gen.js", ".min.js", ".min.css", ".lock")
SKIP_FILENAMES = {"pnpm-lock.yaml", "package-lock.json", "yarn.lock", "Cargo.lock"}

CODE_EXTS = {".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".css"}
DOC_EXTS = {".md"}
LOCALE_TOML_DIRS = {"locales", "locale", "i18n"}

CJK_RE = re.compile(r"[\u4e00-\u9fff]")

DOCS_SESSION_RE = re.compile(
    r"(本次提示|本轮不做|本轮未|本轮没有|上一轮|前轮待提交|未提交\s*Git|升级前已经|"
    r"将本次发布配置合并|安装入口完成\s*Cloudflare\s*首次部署后可用|"
    r"工具改名不改变|该行为不依赖|不再向|不再只取|不再为|不再默认|不再需要|"
    r"旧版|旧配置|旧日志|旧索引|旧版本|已移除|已废弃|/tmp/moc-(?:memory|perf|bench)|附件包含|见附件|"
    r"\bpreviously\b|\bformerly\b|\bno longer\b|\bused to\b|\bthis PR\b)",
    re.IGNORECASE,
)

COMMENT_SESSION_RE = re.compile(
    r"(本次提示|本轮不做|本轮未|本轮没有|本轮改动|本轮重构|上一轮|改动前|旧实现|旧的[^\n]{0,6}(?:实现|路径|逻辑|版本|做法)|计划原文|"
    r"文档契约复核|小\d+：|nit\d+：|方案\s*[AB]\b|2\.0：|ORIGINAL_REQUEST\.md|PROJECT\.md|"
    r"\bpreviously\b|\bformerly\b|\bused to\b|\bno longer\b)",
    re.IGNORECASE,
)

GPT_JARGON_RE = re.compile(
    r"(兜底|落盘|收口|收敛|承接|透出|沿用|丝滑|无缝融合|赋能|闭环|底线保护|安全底线|单段安全门禁|"
    r"\bseamlessly\b|\brobust\b|\bdelve\b|\bleverage\b|\bholistic\b|\belevate\b|\bempower\b)",
    re.IGNORECASE,
)

NEGATION_UNIT_RE = re.compile(
    r"(不会|不能|不代表|不等于|不改变|不修改|不覆盖|不自动|不依赖|不触发|不写入|不调用|"
    r"不宣称|不假定|不承诺|不保证|不要求|不回滚|不构成|不采用|不采信|绝不|永不|并非|不是|"
    r"\bdoes not\b|\bdo not\b|\bwill not\b|\bwon't\b|\bnever\b|\bwithout\b|\bnot a\b|\binstead of\b)",
    re.IGNORECASE,
)

UI_IMPL_LEAK_RE = re.compile(
    r"(u32::MAX|\busize\b|\bmtime\b|expected_modified_ms|SESSION_BUSY|SESSION_LOCKED|"
    r"INVALID_PARAMS|写租约|冻结历史正文|报告指纹|不可变历史版本快照|尚未落盘|落盘保存|"
    r"旧版编排角色|底线保护|安全底线|单段安全门禁|Committing cache atomically|"
    r"immutable version snapshot|DECRQM|DEC 2026|Sidecar Dir)",
)

UI_KEY_ECHO_RE = re.compile(r"^`[a-z][a-z0-9_.-]+`[：:]")

OBVIOUS_DOC_RE = re.compile(
    r"^\s*///\s*(?:构造|创建|设置|获取|返回|解析)[^\n]{0,12}。?\s*$"
)

TOML_KV_RE = re.compile(r'zh\s*=\s*"((?:[^"\\]|\\.)*)"|en\s*=\s*"((?:[^"\\]|\\.)*)"')
TS_KV_RE = re.compile(r'^\s*(?:"([^"]+)"|([A-Za-z0-9_.-]+))\s*:\s*"((?:[^"\\]|\\.)*)",?\s*$')
DATED_DOC_RE = re.compile(r".*-\d{4}-\d{2}-\d{2}\.md$")


@dataclass
class Finding:
    category: str
    surface: str
    path: str
    line: int
    snippet: str


def is_skipped_path(rel: Path, extra_excludes: list[str]) -> bool:
    for part in rel.parts:
        if part in SKIP_DIRS:
            return True
    name = rel.name
    if name in SKIP_FILENAMES or any(name.endswith(s) for s in SKIP_FILE_SUFFIXES):
        return True
    rel_str = rel.as_posix()
    for pat in extra_excludes:
        if pat and pat in rel_str:
            return True
    return False


def clip(text: str, limit: int = 120) -> str:
    s = " ".join(text.strip().split())
    return s if len(s) <= limit else s[: limit - 1] + "…"


def is_locale_toml(rel: Path) -> bool:
    return rel.suffix == ".toml" and any(p in LOCALE_TOML_DIRS for p in rel.parts[:-1])


def is_i18n_ts(rel: Path) -> bool:
    return rel.suffix == ".ts" and "i18n" in rel.parts[:-1] and rel.name in {"zh.ts", "en.ts"}


def is_model_prompt_doc(rel: Path) -> bool:
    # 跳过面向模型的内置技能文档与第三方/本 skill 自身示例文档
    rel_s = rel.as_posix()
    return (
        "/skills/builtin/" in rel_s
        or rel_s.startswith(".agents/skills/de-slop/")
    )


def scan_markdown(root: Path, files: list[Path]) -> tuple[list[Finding], Counter]:
    findings: list[Finding] = []
    counts: Counter = Counter()

    all_md_text = ""
    for p in files:
        try:
            all_md_text += p.read_text(encoding="utf-8", errors="ignore") + "\n"
        except OSError:
            continue

    for path in files:
        rel = path.relative_to(root)
        if is_model_prompt_doc(rel):
            continue
        rel_s = rel.as_posix()
        try:
            lines = path.read_text(encoding="utf-8", errors="ignore").splitlines()
        except OSError:
            continue

        if DATED_DOC_RE.match(path.name):
            ref_hits = all_md_text.count(path.name)
            if ref_hits == 0:
                counts["docs_stale_dated"] += 1
                findings.append(
                    Finding("docs_stale_dated", "docs", rel_s, 1, f"无引用日期文档（{len(lines)} 行）")
                )

        in_fence = False
        for idx, raw in enumerate(lines, 1):
            stripped = raw.strip()
            if stripped.startswith("```") or stripped.startswith("~~~"):
                in_fence = not in_fence
                continue
            if in_fence or not stripped or stripped.startswith("|"):
                continue

            if len(stripped) > 350:
                counts["docs_mega_lines"] += 1
                findings.append(
                    Finding("docs_mega_lines", "docs", rel_s, idx, f"({len(stripped)}字) {clip(stripped)}")
                )

            if DOCS_SESSION_RE.search(stripped):
                counts["docs_session_bleed"] += 1
                findings.append(
                    Finding("docs_session_bleed", "docs", rel_s, idx, clip(stripped))
                )

            negs = NEGATION_UNIT_RE.findall(stripped)
            if len(negs) >= 3:
                counts["docs_over_negation"] += 1
                findings.append(
                    Finding("docs_over_negation", "docs", rel_s, idx, f"({len(negs)}否定) {clip(stripped)}")
                )

            if GPT_JARGON_RE.search(stripped):
                counts["docs_jargon"] += 1
                findings.append(
                    Finding("docs_jargon", "docs", rel_s, idx, clip(stripped))
                )

    return findings, counts


def check_ui_value(
    rel_s: str,
    line_no: int,
    lang: str,
    value: str,
    findings: list[Finding],
    counts: Counter,
    term_counter: Counter,
) -> None:
    if lang == "en" and CJK_RE.search(value) and value.strip() not in {"中文", "繁體中文", "简体中文", "日本語"}:
        counts["ui_en_has_cjk"] += 1
        findings.append(Finding("ui_en_has_cjk", "ui", rel_s, line_no, clip(value)))

    if UI_IMPL_LEAK_RE.search(value):
        counts["ui_impl_leak"] += 1
        findings.append(Finding("ui_impl_leak", "ui", rel_s, line_no, clip(value)))

    if UI_KEY_ECHO_RE.search(value):
        counts["ui_key_echo"] += 1
        findings.append(Finding("ui_key_echo", "ui", rel_s, line_no, clip(value)))

    if lang == "zh" and len(value) > 70:
        counts["ui_long_strings"] += 1
        findings.append(
            Finding("ui_long_strings", "ui", rel_s, line_no, f"({len(value)}字) {clip(value)}")
        )
    elif lang == "en" and len(value) > 150:
        counts["ui_long_strings"] += 1
        findings.append(
            Finding("ui_long_strings", "ui", rel_s, line_no, f"({len(value)}ch) {clip(value)}")
        )

    negs = NEGATION_UNIT_RE.findall(value)
    if len(negs) >= 2:
        counts["ui_defensive_negation"] += 1
        findings.append(
            Finding("ui_defensive_negation", "ui", rel_s, line_no, f"({len(negs)}否定) {clip(value)}")
        )

    if GPT_JARGON_RE.search(value):
        counts["ui_jargon"] += 1
        findings.append(Finding("ui_jargon", "ui", rel_s, line_no, clip(value)))

    if lang == "zh" and CJK_RE.search(value):
        for en_w, zh_w in (
            ("model", "模型"),
            ("session", "会话"),
            ("context", "上下文"),
            ("subagent", "子代理"),
            ("sandbox", "沙盒"),
            ("plugin", "插件"),
        ):
            if re.search(rf"(?<![A-Za-z0-9_./-]){en_w}(?![A-Za-z0-9_./-])", value):
                term_counter[f"{en_w}(en_in_zh)"] += 1
            if zh_w in value:
                term_counter[f"{zh_w}(zh)"] += 1


def scan_ui(root: Path, files: list[Path]) -> tuple[list[Finding], Counter, Counter]:
    findings: list[Finding] = []
    counts: Counter = Counter()
    term_counter: Counter = Counter()

    for path in files:
        rel = path.relative_to(root)
        rel_s = rel.as_posix()
        try:
            lines = path.read_text(encoding="utf-8", errors="ignore").splitlines()
        except OSError:
            continue

        if is_locale_toml(rel):
            for idx, raw in enumerate(lines, 1):
                if raw.lstrip().startswith("#"):
                    continue
                for m in TOML_KV_RE.finditer(raw):
                    if m.group(1) is not None:
                        check_ui_value(rel_s, idx, "zh", m.group(1), findings, counts, term_counter)
                    elif m.group(2) is not None:
                        check_ui_value(rel_s, idx, "en", m.group(2), findings, counts, term_counter)
        elif is_i18n_ts(rel):
            lang = "zh" if rel.name == "zh.ts" else "en"
            for idx, raw in enumerate(lines, 1):
                m = TS_KV_RE.match(raw)
                if m:
                    check_ui_value(rel_s, idx, lang, m.group(3), findings, counts, term_counter)

    return findings, counts, term_counter


def extract_comments(path: Path) -> list[tuple[int, str, bool]]:
    ext = path.suffix
    try:
        lines = path.read_text(encoding="utf-8", errors="ignore").splitlines()
    except OSError:
        return []

    out: list[tuple[int, str, bool]] = []
    in_block = False
    n = len(lines)
    for idx, raw in enumerate(lines, 1):
        s = raw.strip()
        if ext == ".py":
            if s.startswith("#") and not s.startswith("#!"):
                out.append((idx, s, False))
            continue

        if in_block:
            out.append((idx, s, False))
            if "*/" in s:
                in_block = False
            continue

        if s.startswith("//"):
            is_standalone_doc = (
                s.startswith("///")
                and not s.startswith("////")
                and (idx == 1 or not lines[idx - 2].strip().startswith("///"))
                and (idx == n or not lines[idx].strip().startswith("///"))
            )
            out.append((idx, s, is_standalone_doc))
        elif s.startswith("/*"):
            out.append((idx, s, False))
            if "*/" not in s[2:]:
                in_block = True
    return out


def scan_comments(root: Path, files: list[Path]) -> tuple[list[Finding], Counter]:
    findings: list[Finding] = []
    counts: Counter = Counter()

    for path in files:
        rel = path.relative_to(root)
        rel_s = rel.as_posix()
        if rel_s.startswith(".agents/skills/de-slop/"):
            continue
        for idx, text, is_standalone_doc in extract_comments(path):
            if COMMENT_SESSION_RE.search(text):
                counts["comments_session_bleed"] += 1
                findings.append(Finding("comments_session_bleed", "comments", rel_s, idx, clip(text)))

            if GPT_JARGON_RE.search(text):
                counts["comments_jargon"] += 1
                findings.append(Finding("comments_jargon", "comments", rel_s, idx, clip(text)))

            if len(NEGATION_UNIT_RE.findall(text)) >= 3:
                counts["comments_over_negation"] += 1
                findings.append(Finding("comments_over_negation", "comments", rel_s, idx, clip(text)))

            if path.suffix == ".rs" and is_standalone_doc and OBVIOUS_DOC_RE.match(text):
                counts["comments_obvious_doc"] += 1
                findings.append(Finding("comments_obvious_doc", "comments", rel_s, idx, clip(text)))

    return findings, counts


def collect_files(root: Path, excludes: list[str]) -> tuple[list[Path], list[Path], list[Path]]:
    docs: list[Path] = []
    ui: list[Path] = []
    code: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        base = Path(dirpath)
        for fname in sorted(filenames):
            p = base / fname
            rel = p.relative_to(root)
            if is_skipped_path(rel, excludes):
                continue
            if rel.suffix in DOC_EXTS:
                docs.append(p)
            if is_locale_toml(rel) or is_i18n_ts(rel):
                ui.append(p)
            if rel.suffix in CODE_EXTS:
                code.append(p)
    return docs, ui, code


def main() -> int:
    parser = argparse.ArgumentParser(description="扫描代码库中的文案、文档与注释 AI slop")
    parser.add_argument("target", nargs="?", default=".", help="待扫描目录（默认当前目录）")
    parser.add_argument(
        "--surface",
        choices=("all", "docs", "ui", "comments"),
        default="all",
        help="限制扫描表面",
    )
    parser.add_argument("--json", action="store_true", help="输出 JSON 格式")
    parser.add_argument("--max-examples", type=int, default=8, help="每类最多展示的示例条数")
    parser.add_argument("--exclude", action="append", default=[], help="排除包含该子串的路径")
    args = parser.parse_args()

    root = Path(args.target).resolve()
    if not root.exists():
        print(f"目标路径不存在：{root}", file=sys.stderr)
        return 2

    docs_files, ui_files, code_files = collect_files(root, args.exclude)

    all_findings: list[Finding] = []
    total_counts: Counter = Counter()
    term_counter: Counter = Counter()

    if args.surface in ("all", "docs"):
        f, c = scan_markdown(root, docs_files)
        all_findings.extend(f)
        total_counts.update(c)

    if args.surface in ("all", "ui"):
        f, c, tc = scan_ui(root, ui_files)
        all_findings.extend(f)
        total_counts.update(c)
        term_counter.update(tc)

    if args.surface in ("all", "comments"):
        f, c = scan_comments(root, code_files)
        all_findings.extend(f)
        total_counts.update(c)

    by_file: Counter = Counter(f.path for f in all_findings)
    by_cat: dict[str, list[Finding]] = defaultdict(list)
    for item in all_findings:
        by_cat[item.category].append(item)

    if args.json:
        payload = {
            "root": str(root),
            "counts": dict(total_counts),
            "term_drift": dict(term_counter),
            "top_files": by_file.most_common(25),
            "findings": [asdict(f) for f in all_findings],
        }
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return 0

    print(f"=== de-slop 扫描报告：{root} ===")
    print(f"总命中数：{sum(total_counts.values())}（涉及 {len(by_file)} 个文件）\n")
    print("分类统计：")
    for cat, cnt in sorted(total_counts.items()):
        print(f"  - {cat}: {cnt}")

    if term_counter:
        print("\n中文 UI 术语分布（检查中英混用漂移）：")
        for pair in (
            ("model(en_in_zh)", "模型(zh)"),
            ("session(en_in_zh)", "会话(zh)"),
            ("context(en_in_zh)", "上下文(zh)"),
            ("subagent(en_in_zh)", "子代理(zh)"),
            ("sandbox(en_in_zh)", "沙盒(zh)"),
            ("plugin(en_in_zh)", "插件(zh)"),
        ):
            a, b = term_counter[pair[0]], term_counter[pair[1]]
            if a or b:
                print(f"  - {pair[0]}={a} vs {pair[1]}={b}")

    if by_file:
        print("\n热点文件 Top 20：")
        for fp, cnt in by_file.most_common(20):
            print(f"  {cnt:4d}  {fp}")

    if args.max_examples > 0:
        print("\n各类示例：")
        for cat in sorted(by_cat):
            items = by_cat[cat]
            print(f"\n[{cat}]（共 {len(items)} 条，展示前 {min(len(items), args.max_examples)} 条）")
            for item in items[: args.max_examples]:
                print(f"  {item.path}:{item.line}  {item.snippet}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
