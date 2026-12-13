// 面向非正则用户的即时正则解析、语义翻译、正反例合成与实时沙箱试测引擎（零外部依赖）。
//
// 严格对齐 moc-core 的 Rust `grep-regex` 单行匹配语义（拒绝环视与反向引用，支持行首 `(?i)` 等内联标志），
// 并在客户端 0ms 输出：
// 1. 带原文字符区间的自然语言步骤流（供表达式 ↔ 胶囊双向悬停高亮）；
// 2. 自动诊断与一键修复（漏写起止锚点、疑似未转义点号、过宽正则、复合命令符）；
// 3. 确定性合成的命中/未命中样例与安全底线拦截标识；
// 4. 实时单条样例测试器（兼容普通路径/前缀与正则两种模式）。

export type RuleDomain = "dir" | "command";
export type RuleMode = "plain" | "regex";
export type VisualLocale = "zh" | "en";

export type RegexStepKind =
  | "flag"
  | "anchor"
  | "literal"
  | "charset"
  | "wildcard"
  | "choice"
  | "group";

export interface RegexStep {
  id: string;
  kind: RegexStepKind;
  label: string;
  detail?: string;
  choices?: string[];
  quantifier?: string;
  /** 在原始正则串中的左闭右开 UTF-16 区间，供双向悬停高亮。 */
  span: [number, number];
  /** 是否属于过宽通配（如 `.*`、`.+`）。 */
  broad?: boolean;
}

export interface RegexDiagnostic {
  id: string;
  severity: "error" | "warn";
  message: string;
  fix?: {
    label: string;
    apply: (pattern: string) => string;
  };
}

export interface ExampleCase {
  text: string;
  matched: boolean;
  /** 虽命中正则，但会被后端安全底线或单段限制拦截。 */
  protected?: boolean;
  matchSpan?: [number, number];
  note?: string;
}

export interface RegexAnalysis {
  valid: boolean;
  /** 语法合法且未命中后端会拒绝的硬错误（如匹配空串或 `/`）。 */
  acceptable: boolean;
  steps: RegexStep[];
  summary: string;
  diagnostics: RegexDiagnostic[];
  matches: ExampleCase[];
  nonMatches: ExampleCase[];
  compileError?: string;
}

export interface SampleVerdict {
  verdict: "allow" | "no_match" | "protected" | "invalid";
  matchSpan?: [number, number];
  reason: string;
}

export interface RegexPreset {
  id: string;
  label: { zh: string; en: string };
  pattern: string;
}

export const REGEX_PRESETS: Record<RuleDomain, readonly RegexPreset[]> = {
  dir: [
    {
      id: "dir_prefix",
      label: { zh: "子目录前缀", en: "Subtree prefix" },
      pattern: "^/tmp/moc-[a-z0-9_-]+(/.*)?$",
    },
    {
      id: "dir_numbered",
      label: { zh: "编号缓存目录", en: "Numbered dir" },
      pattern: "^/var/tmp/build-[0-9]+$",
    },
    {
      id: "dir_multi",
      label: { zh: "多个固定目录", en: "Multiple dirs" },
      pattern: "^(/tmp/work|/var/tmp/cache)(/.*)?$",
    },
  ],
  command: [
    {
      id: "cmd_subcommands",
      label: { zh: "多个子命令", en: "Subcommands" },
      pattern: "^git (status|diff|log)(\\s.*)?$",
    },
    {
      id: "cmd_scripts",
      label: { zh: "指定构建脚本", en: "Named scripts" },
      pattern: "^npm run (build|test|lint)$",
    },
    {
      id: "cmd_scoped_rm",
      label: { zh: "受限临时清理", en: "Scoped tmp clean" },
      pattern: "^rm -r /tmp/build-[a-z0-9_-]+$",
    },
  ],
};

// ---------- 内部 AST 结构 ----------

type AstNode =
  | { type: "anchor"; raw: "^" | "$" | "\\b" | "\\B"; start: number; end: number }
  | { type: "literal"; value: string; start: number; end: number }
  | { type: "any"; start: number; end: number }
  | {
      type: "charset";
      raw: string;
      negated: boolean;
      labelZh: string;
      labelEn: string;
      sample: string;
      altSample: string;
      start: number;
      end: number;
    }
  | { type: "group"; branches: AstNode[][]; start: number; end: number }
  | {
      type: "repeat";
      inner: AstNode;
      min: number;
      max: number | null;
      lazy: boolean;
      start: number;
      end: number;
    };

interface ParseSuccess {
  ok: true;
  flags: string;
  flagNodes: { raw: string; start: number; end: number; descZh: string; descEn: string }[];
  bodyStart: number;
  branches: AstNode[][];
}

interface ParseFailure {
  ok: false;
  error: string;
  unsupported?: boolean;
}

const NON_PREFIXABLE_DANGER_VERBS = new Set([
  "rm",
  "rmdir",
  "rd",
  "del",
  "erase",
  "remove-item",
  "ri",
  "find",
  "robocopy",
  "shred",
  "unlink",
  "wipefs",
  "srm",
  "trash",
  "mke2fs",
  "mkdosfs",
  "mkntfs",
  "mkexfatfs",
  "mkudffs",
  "mkhfs",
  "mkswap",
  "dd",
  "fdisk",
  "sfdisk",
  "parted",
  "sgdisk",
  "format",
  "diskpart",
  "shutdown",
  "reboot",
  "halt",
  "poweroff",
  "kill",
  "pkill",
  "skill",
  "clear-disk",
  "initialize-disk",
  "remove-partition",
  "format-volume",
  "stop-computer",
  "restart-computer",
  "lvremove",
  "vgremove",
  "pvremove",
  "cryptsetup",
  "zpool",
  "zfs",
  "userdel",
  "groupdel",
  "deluser",
  "delgroup",
  "swapoff",
  "chmod",
  "chown",
  "chgrp",
]);

const SHELL_WRAPPERS = new Set([
  "sudo",
  "doas",
  "pkexec",
  "run0",
  "env",
  "xargs",
  "command",
  "builtin",
  "nohup",
  "timeout",
  "watch",
  "sh",
  "bash",
  "zsh",
  "dash",
  "ksh",
  "eval",
  "exec",
  "setsid",
  "stdbuf",
  "cmd",
  "powershell",
  "pwsh",
  "wsl",
  "iex",
  "invoke-expression",
]);

const POSIX_SYSTEM_ROOTS = new Set([
  "etc",
  "usr",
  "var",
  "bin",
  "sbin",
  "lib",
  "lib32",
  "lib64",
  "boot",
  "root",
  "home",
  "opt",
  "srv",
  "sys",
  "proc",
  "dev",
  "mnt",
  "media",
  "run",
]);

const WINDOWS_SYSTEM_ROOTS = new Set([
  "windows",
  "program files",
  "program files (x86)",
  "programdata",
  "system volume information",
  "$recycle.bin",
]);

function normalizeVerb(word: string): string {
  const base =
    word
      .replace(/^['"]|['"]$/g, "")
      .split(/[/\\]/)
      .pop()
      ?.toLowerCase() ?? "";
  return base.replace(/\.(exe|bat|cmd|com)$/, "");
}

function isNonPrefixableVerb(verb: string): boolean {
  const name = normalizeVerb(verb);
  return name.startsWith("mkfs") || NON_PREFIXABLE_DANGER_VERBS.has(name);
}

/** 轻量检测静态路径是否属于安全授权目录（与 Rust `NormalizedPath::is_safe_grant_dir` 对齐）。 */
export function isSafeFolderPath(raw: string): { ok: boolean; reason?: "relative" | "unsafe" } {
  const trimmed = raw.trim();
  if (!trimmed) return { ok: false, reason: "relative" };
  if (trimmed === "~" || /^~[/\\]*$/.test(trimmed)) {
    return { ok: false, reason: "unsafe" };
  }
  if (trimmed.startsWith("~/") || trimmed.startsWith("~\\")) {
    const segs = trimmed
      .slice(2)
      .split(/[/\\]+/)
      .filter((s) => s && s !== ".");
    if (segs.length === 0 || segs.includes("..")) {
      return { ok: false, reason: "unsafe" };
    }
    return { ok: true };
  }
  // Windows 盘符路径 `C:\...`
  if (/^[a-zA-Z]:[/\\]/.test(trimmed)) {
    const segs = trimmed
      .slice(3)
      .split(/[/\\]+/)
      .filter((s) => s && s !== ".");
    if (segs.length === 0 || segs.includes("..")) return { ok: false, reason: "unsafe" };
    const first = segs[0].toLowerCase();
    if ((first === "users" || WINDOWS_SYSTEM_ROOTS.has(first)) && segs.length < 3) {
      return { ok: false, reason: "unsafe" };
    }
    return { ok: true };
  }
  if (trimmed.startsWith("/")) {
    const segs = trimmed.split(/\/+/).filter((s) => s && s !== ".");
    if (segs.length === 0 || segs.includes("..")) return { ok: false, reason: "unsafe" };
    const first = segs[0].toLowerCase();
    if (first.length === 1 && /^[a-z]$/.test(first) && segs.length === 1) {
      return { ok: false, reason: "unsafe" };
    }
    if (first === "mnt" && segs.length <= 2 && (!segs[1] || /^[a-z]$/i.test(segs[1]))) {
      return { ok: false, reason: "unsafe" };
    }
    if (first === "tmp") return { ok: true };
    if (first === "private" && segs[1]?.toLowerCase() === "tmp") return { ok: true };
    if ((first === "users" || POSIX_SYSTEM_ROOTS.has(first)) && segs.length < 3) {
      return { ok: false, reason: "unsafe" };
    }
    return { ok: true };
  }
  return { ok: false, reason: "relative" };
}

/** 粗略判断某测试路径是否命中 Critical 根/家目录/顶层系统目录。 */
function isCriticalSamplePath(sample: string): boolean {
  const trimmed = sample.trim();
  if (!trimmed) return false;
  if (trimmed === "/" || trimmed === "\\" || /^~[/\\*]*$/.test(trimmed)) return true;
  if (/^[a-zA-Z]:[/\\]*$/.test(trimmed)) return true;
  if (trimmed.startsWith("/")) {
    const segs = trimmed.split(/\/+/).filter(Boolean);
    if (segs.length === 0) return true;
    const first = segs[0].toLowerCase();
    if (first === "tmp") return segs.length === 1;
    if (POSIX_SYSTEM_ROOTS.has(first) && segs.length <= 2) return true;
  }
  return false;
}

/** 拆分简单单段命令词元；含复合链、重定向、子 shell、前导赋值或壳包装器时返回 null。 */
function tokenizeSimpleCommand(input: string): string[] | null {
  const trimmed = input.trim();
  if (!trimmed || /[\r\n]/.test(trimmed)) return null;
  const tokens: string[] = [];
  let current = "";
  let inSingle = false;
  let inDouble = false;
  let hasToken = false;

  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (inSingle) {
      if (ch === "'") inSingle = false;
      else current += ch;
      continue;
    }
    if (inDouble) {
      if (ch === "\\" && i + 1 < trimmed.length) {
        current += trimmed[i + 1];
        i++;
        continue;
      }
      if (ch === "`" || (ch === "$" && trimmed[i + 1] === "(")) return null;
      if (ch === '"') inDouble = false;
      else current += ch;
      continue;
    }
    if (ch === "'") {
      inSingle = true;
      hasToken = true;
      continue;
    }
    if (ch === '"') {
      inDouble = true;
      hasToken = true;
      continue;
    }
    if (ch === "\\" && i + 1 < trimmed.length) {
      current += trimmed[i + 1];
      hasToken = true;
      i++;
      continue;
    }
    if (
      ch === ";" ||
      ch === "|" ||
      ch === "&" ||
      ch === ">" ||
      ch === "<" ||
      ch === "`" ||
      (ch === "$" && trimmed[i + 1] === "(")
    ) {
      return null;
    }
    if (/\s/.test(ch)) {
      if (hasToken) {
        tokens.push(current);
        current = "";
        hasToken = false;
      }
      continue;
    }
    current += ch;
    hasToken = true;
  }
  if (inSingle || inDouble) return null;
  if (hasToken) tokens.push(current);
  if (tokens.length === 0) return null;

  const first = tokens[0];
  if (first.includes("=") || first.includes("$") || first.includes("`")) return null;
  const head = normalizeVerb(first);
  if (!head || SHELL_WRAPPERS.has(head)) return null;
  return tokens;
}

/** 校验普通（非正则）规则，给出即时的前端校验与温柔提示。 */
export function validatePlainRule(
  domain: RuleDomain,
  rawRule: string,
  locale: VisualLocale,
): { ok: boolean; error?: string; hint?: string } {
  const zh = locale === "zh";
  const trimmed = rawRule.trim();
  if (!trimmed) {
    return { ok: false };
  }
  if (trimmed.startsWith("re:")) {
    return {
      ok: false,
      error: zh
        ? "检测到 re: 前缀，请切换到「正则」模式以获得实时可视化"
        : "Detected re: prefix — switch to Regex mode for live visualization",
    };
  }
  if (domain === "dir") {
    const check = isSafeFolderPath(trimmed);
    if (!check.ok) {
      if (check.reason === "relative") {
        return {
          ok: false,
          error: zh
            ? "请输入绝对路径或以 ~ 开头的路径（如 ~/tmp 或 /tmp）"
            : "Enter an absolute path or a path starting with ~ (e.g. ~/tmp or /tmp)",
        };
      }
      return {
        ok: false,
        error: zh
          ? "出于安全考虑，不能将根目录、家目录本身或顶层系统目录设为默认允许"
          : "Cannot allow root, the home directory itself, or top-level system directories",
      };
    }
    return {
      ok: true,
      hint: zh
        ? `允许读写 ${trimmed} 及其子项，以及删除其严格子项（删除目录本身仍需确认）`
        : `Allows reading, writing, and deleting strict sub-items inside ${trimmed} (deleting the folder itself still asks)`,
    };
  }

  const tokens = tokenizeSimpleCommand(trimmed);
  if (!tokens) {
    return {
      ok: false,
      error: zh
        ? "普通前缀仅支持单段简单命令（不可含 &&、;、|、重定向、环境变量赋值或 sudo/bash 等包装器）"
        : "Plain prefixes only allow a single simple command (no &&, ;, |, redirects, env prefixes, or wrappers)",
    };
  }
  const head = normalizeVerb(tokens[0]);
  if (isNonPrefixableVerb(head)) {
    return {
      ok: false,
      error: zh
        ? `出于安全考虑，普通前缀不允许放行删除/毁灭动词 ${head}；请改配「允许的文件夹」或使用受限正则`
        : `Delete/destructive verb ${head} cannot be allowed as a bare prefix — add an Allowed Folder or a constrained regex instead`,
    };
  }
  return {
    ok: true,
    hint: zh
      ? `将免确认放行以「${tokens.join(" ")}」开头的单段简单命令（复合链与重定向仍会拦截）`
      : `Auto-approves single simple commands starting with "${tokens.join(" ")}" (chains & redirects still ask)`,
  };
}

// ---------- 正则 AST 解析器 ----------

function parseRegexAst(pattern: string, locale: VisualLocale): ParseSuccess | ParseFailure {
  const zh = locale === "zh";
  let pos = 0;
  let flags = "";
  const flagNodes: ParseSuccess["flagNodes"] = [];

  const peek = () => (pos < pattern.length ? pattern[pos] : null);

  // 支持行首连续内联标志（Rust `(?i)` / `(?m)` / `(?s)` 语法），同步翻译为 JS RegExp flags。
  while (pattern.startsWith("(?", pos)) {
    const start = pos;
    let cursor = pos + 2;
    let flagChunk = "";
    let validFlagPrefix = false;
    while (cursor < pattern.length) {
      const ch = pattern[cursor];
      if (ch === ")") {
        validFlagPrefix = flagChunk.length > 0;
        cursor++;
        break;
      }
      if ("imsuxU-".includes(ch)) {
        flagChunk += ch;
        cursor++;
      } else {
        break;
      }
    }
    if (!validFlagPrefix) break;
    let negated = false;
    const descsZh: string[] = [];
    const descsEn: string[] = [];
    for (const ch of flagChunk) {
      if (ch === "-") {
        negated = true;
        continue;
      }
      if (!negated && (ch === "i" || ch === "m" || ch === "s") && !flags.includes(ch)) {
        flags += ch;
      }
      if (ch === "i" && !negated) {
        descsZh.push("忽略大小写");
        descsEn.push("case-insensitive");
      } else if (ch === "s" && !negated) {
        descsZh.push(". 匹配换行");
        descsEn.push("dot matches newline");
      } else if (ch === "m" && !negated) {
        descsZh.push("多行锚点");
        descsEn.push("multiline anchors");
      }
    }
    flagNodes.push({
      raw: pattern.slice(start, cursor),
      start,
      end: cursor,
      descZh: descsZh.join("、") || "内联标志",
      descEn: descsEn.join(", ") || "inline flag",
    });
    pos = cursor;
  }

  const bodyStart = pos;

  function parseAlternation(inGroup: boolean): AstNode[][] {
    const branches: AstNode[][] = [];
    while (true) {
      branches.push(parseSequence(inGroup));
      if (peek() === "|") {
        pos++;
      } else {
        break;
      }
    }
    return branches;
  }

  function parseSequence(inGroup: boolean): AstNode[] {
    const nodes: AstNode[] = [];
    while (pos < pattern.length) {
      const ch = pattern[pos];
      if (ch === "|") break;
      if (ch === ")") {
        if (inGroup) break;
        throw new ParseErr(
          zh ? `第 ${pos + 1} 位存在多余的右括号 )` : `Unmatched closing ')' at column ${pos + 1}`,
        );
      }
      if (ch === "^" || ch === "$") {
        const start = pos++;
        nodes.push({ type: "anchor", raw: ch, start, end: pos });
        continue;
      }
      if (ch === ".") {
        const start = pos++;
        nodes.push(attachQuantifier({ type: "any", start, end: pos }));
        continue;
      }
      if (ch === "(") {
        const group = parseGroup();
        if (group) nodes.push(attachQuantifier(group));
        continue;
      }
      if (ch === "[") {
        nodes.push(attachQuantifier(parseCharClass()));
        continue;
      }
      if (ch === "\\") {
        const esc = parseEscape();
        const item = esc.type === "anchor" ? esc : attachQuantifier(esc);
        pushOrMergeLiteral(nodes, item);
        continue;
      }
      if (ch === "*" || ch === "+" || ch === "?") {
        throw new ParseErr(
          zh
            ? `第 ${pos + 1} 位的量词「${ch}」前缺少可重复的字符或分组`
            : `Quantifier '${ch}' at column ${pos + 1} has nothing to repeat`,
        );
      }
      const start = pos++;
      const atom = attachQuantifier({ type: "literal", value: ch, start, end: pos });
      pushOrMergeLiteral(nodes, atom);
    }
    return nodes;
  }

  function parseGroup(): AstNode | null {
    const start = pos++; // '('
    if (peek() === "?") {
      pos++;
      const next = peek();
      if (next === ":") {
        pos++;
      } else if (next === "=" || next === "!" || next === "<") {
        throw new ParseErr(
          zh
            ? "Rust 正则引擎不支持环视断言 (?= / ?! / ?<=)，请改用普通分组或起止锚点"
            : "Rust regex engine does not support lookaround (?= / ?! / ?<=); use groups or anchors instead",
          true,
        );
      } else if (next && "imsuxU-".includes(next)) {
        while (pos < pattern.length) {
          const f = pattern[pos];
          if (f === ")") {
            pos++;
            return null;
          }
          if (f === ":") {
            pos++;
            break;
          }
          if ("imsuxU-".includes(f)) {
            pos++;
          } else {
            throw new ParseErr(
              zh ? `第 ${pos + 1} 位内联标志无效` : `Invalid inline flag at column ${pos + 1}`,
            );
          }
        }
      } else {
        throw new ParseErr(
          zh
            ? `第 ${start + 1} 位分组语法 (? 无效`
            : `Invalid group syntax '(?' at column ${start + 1}`,
        );
      }
    }
    const branches = parseAlternation(true);
    if (peek() !== ")") {
      throw new ParseErr(
        zh ? `第 ${start + 1} 位的左括号 ( 未闭合` : `Unclosed '(' opened at column ${start + 1}`,
      );
    }
    pos++;
    return { type: "group", branches, start, end: pos };
  }

  function parseCharClass(): AstNode {
    const start = pos++; // '['
    let negated = false;
    if (peek() === "^") {
      negated = true;
      pos++;
    }
    let raw = "";
    let firstSample = "";
    let altSample = "";
    let closed = false;
    while (pos < pattern.length) {
      const ch = pattern[pos++];
      if (ch === "]" && raw.length > 0) {
        closed = true;
        break;
      }
      if (ch === "\\" && pos < pattern.length) {
        const next = pattern[pos++];
        raw += `\\${next}`;
        const picked = next === "d" ? "1" : next === "s" ? " " : next === "w" ? "a" : next;
        if (!firstSample) firstSample = picked;
        else if (!altSample && picked !== firstSample) altSample = picked;
        continue;
      }
      raw += ch;
      if (ch !== "-") {
        if (!firstSample) firstSample = ch;
        else if (!altSample && ch !== firstSample) altSample = ch;
      }
    }
    if (!closed) {
      throw new ParseErr(
        zh ? `第 ${start + 1} 位的字符集 [ 未闭合` : `Unclosed '[' opened at column ${start + 1}`,
      );
    }
    // 从范围如 a-z / 0-9 选更有代表性的第二样本，让示例更像真实数据。
    if (raw.includes("0-9") && (!altSample || altSample === firstSample)) altSample = "2";
    if (raw.includes("a-z") && (!altSample || altSample === firstSample)) altSample = "b";
    if (!firstSample) firstSample = "a";
    if (!altSample) altSample = firstSample;

    const sample = negated ? (raw.includes("/") ? "a" : "x") : firstSample;
    const second = negated ? (raw.includes("/") ? "b" : "y") : altSample;
    const { labelZh, labelEn } = describeCharClass(raw, negated);
    return {
      type: "charset",
      raw,
      negated,
      labelZh,
      labelEn,
      sample,
      altSample: second,
      start,
      end: pos,
    };
  }

  function parseEscape(): AstNode {
    const start = pos++; // '\'
    if (pos >= pattern.length) {
      throw new ParseErr(
        zh ? "末尾存在悬空的反斜杠 \\" : "Trailing backslash '\\' at end of pattern",
      );
    }
    const ch = pattern[pos++];
    if (ch >= "1" && ch <= "9") {
      throw new ParseErr(
        zh
          ? `Rust 正则引擎不支持反向引用 \\${ch}`
          : `Rust regex engine does not support backreference \\${ch}`,
        true,
      );
    }
    if (ch === "b" || ch === "B") {
      return { type: "anchor", raw: ch === "b" ? "\\b" : "\\B", start, end: pos };
    }
    if (ch === "d") {
      return {
        type: "charset",
        raw: "\\d",
        negated: false,
        labelZh: "数字",
        labelEn: "digit",
        sample: "1",
        altSample: "2",
        start,
        end: pos,
      };
    }
    if (ch === "D") {
      return {
        type: "charset",
        raw: "\\D",
        negated: true,
        labelZh: "非数字",
        labelEn: "non-digit",
        sample: "a",
        altSample: "b",
        start,
        end: pos,
      };
    }
    if (ch === "w") {
      return {
        type: "charset",
        raw: "\\w",
        negated: false,
        labelZh: "字母/数字/下划线",
        labelEn: "word char",
        sample: "a",
        altSample: "1",
        start,
        end: pos,
      };
    }
    if (ch === "W") {
      return {
        type: "charset",
        raw: "\\W",
        negated: true,
        labelZh: "非词字符",
        labelEn: "non-word",
        sample: "-",
        altSample: "_",
        start,
        end: pos,
      };
    }
    if (ch === "s") {
      return {
        type: "charset",
        raw: "\\s",
        negated: false,
        labelZh: "空白",
        labelEn: "whitespace",
        sample: " ",
        altSample: " ",
        start,
        end: pos,
      };
    }
    if (ch === "S") {
      return {
        type: "charset",
        raw: "\\S",
        negated: true,
        labelZh: "非空白字符",
        labelEn: "non-space",
        sample: "a",
        altSample: "b",
        start,
        end: pos,
      };
    }
    const lit = ch === "t" ? "\t" : ch === "n" ? "\n" : ch;
    return { type: "literal", value: lit, start, end: pos };
  }

  function attachQuantifier(node: AstNode): AstNode {
    const ch = peek();
    if (!ch) return node;
    let min: number | null = null;
    let max: number | null = null;
    if (ch === "?") {
      pos++;
      min = 0;
      max = 1;
    } else if (ch === "*") {
      pos++;
      min = 0;
      max = null;
    } else if (ch === "+") {
      pos++;
      min = 1;
      max = null;
    } else if (ch === "{") {
      const parsed = parseBraceQuantifier();
      if (parsed) {
        min = parsed[0];
        max = parsed[1];
      }
    }
    if (min === null) return node;
    let lazy = false;
    if (peek() === "?") {
      lazy = true;
      pos++;
    }
    return { type: "repeat", inner: node, min, max, lazy, start: node.start, end: pos };
  }

  function parseBraceQuantifier(): [number, number | null] | null {
    const save = pos;
    pos++; // '{'
    const minStr = takeDigits();
    if (!minStr) {
      pos = save;
      return null;
    }
    const min = Number(minStr);
    if (peek() === "}") {
      pos++;
      return [min, min];
    }
    if (peek() === ",") {
      pos++;
      if (peek() === "}") {
        pos++;
        return [min, null];
      }
      const maxStr = takeDigits();
      if (!maxStr || peek() !== "}") {
        pos = save;
        return null;
      }
      const max = Number(maxStr);
      if (max < min) {
        throw new ParseErr(
          zh
            ? `花括号次数上限 ${max} 不能小于下限 ${min}`
            : `Repetition max (${max}) cannot be less than min (${min})`,
        );
      }
      pos++;
      return [min, max];
    }
    pos = save;
    return null;
  }

  function takeDigits(): string {
    let out = "";
    while (pos < pattern.length && pattern[pos] >= "0" && pattern[pos] <= "9") {
      out += pattern[pos++];
    }
    return out;
  }

  try {
    const branches = parseAlternation(false);
    return { ok: true, flags, flagNodes, bodyStart, branches };
  } catch (err) {
    if (err instanceof ParseErr) {
      return { ok: false, error: err.message, unsupported: err.unsupported };
    }
    return { ok: false, error: String(err) };
  }
}

class ParseErr extends Error {
  unsupported?: boolean;
  constructor(message: string, unsupported?: boolean) {
    super(message);
    this.unsupported = unsupported;
  }
}

function pushOrMergeLiteral(nodes: AstNode[], next: AstNode): void {
  const prev = nodes.at(-1);
  if (prev?.type === "literal" && next.type === "literal") {
    prev.value += next.value;
    prev.end = next.end;
  } else {
    nodes.push(next);
  }
}

function describeCharClass(raw: string, negated: boolean): { labelZh: string; labelEn: string } {
  if (negated) {
    if (raw === "/") return { labelZh: "非斜杠字符", labelEn: "non-slash" };
    if (raw === "\\s") return { labelZh: "非空白字符", labelEn: "non-space" };
    return { labelZh: `除 [${raw}] 外`, labelEn: `not [${raw}]` };
  }
  switch (raw) {
    case "0-9":
      return { labelZh: "数字", labelEn: "digit" };
    case "a-z":
      return { labelZh: "小写字母", labelEn: "lowercase" };
    case "A-Z":
      return { labelZh: "大写字母", labelEn: "uppercase" };
    case "a-zA-Z":
      return { labelZh: "英文字母", labelEn: "letter" };
    case "a-z0-9":
    case "a-zA-Z0-9":
      return { labelZh: "字母或数字", labelEn: "alphanumeric" };
    case "a-z0-9_-":
    case "a-z0-9-_":
    case "a-zA-Z0-9_-":
    case "a-zA-Z0-9-_":
      return { labelZh: "字母/数字/连字符", labelEn: "slug char" };
    case "0-9a-f":
    case "0-9a-fA-F":
      return { labelZh: "十六进制字符", labelEn: "hex digit" };
    default:
      return { labelZh: `字符集 [${raw}]`, labelEn: `any of [${raw}]` };
  }
}

function formatQuantifier(min: number, max: number | null, locale: VisualLocale): string {
  const zh = locale === "zh";
  if (min === 0 && max === 1) return zh ? "可选" : "optional";
  if (min === 0 && max === null) return zh ? "0+ 次" : "0+";
  if (min === 1 && max === null) return zh ? "1+ 次" : "1+";
  if (max !== null && min === max) return zh ? `${min} 次` : `${min}×`;
  if (max !== null) return zh ? `${min}–${max} 次` : `${min}–${max}×`;
  return zh ? `${min}+ 次` : `${min}+`;
}

// ---------- AST → 语义步骤流 ----------

function buildSteps(parsed: ParseSuccess, locale: VisualLocale): RegexStep[] {
  const zh = locale === "zh";
  const steps: RegexStep[] = [];
  let seq = 0;

  for (const flag of parsed.flagNodes) {
    steps.push({
      id: `f-${seq++}`,
      kind: "flag",
      label: zh ? flag.descZh : flag.descEn,
      detail: flag.raw,
      span: [flag.start, flag.end],
    });
  }

  if (parsed.branches.length > 1) {
    const choices = parsed.branches.slice(0, 6).map((b) => compactBranchText(b, locale));
    steps.push({
      id: `alt-${seq++}`,
      kind: "choice",
      label: zh ? "任选其一" : "Any of",
      choices,
      span: [parsed.bodyStart, parsed.branches.at(-1)?.at(-1)?.end ?? parsed.bodyStart],
    });
    return steps;
  }

  for (const node of parsed.branches[0] ?? []) {
    steps.push(nodeToStep(node, locale, `s-${seq++}`));
  }
  return steps;
}

function nodeToStep(node: AstNode, locale: VisualLocale, id: string): RegexStep {
  const zh = locale === "zh";
  switch (node.type) {
    case "anchor": {
      const labelMap: Record<typeof node.raw, [string, string]> = {
        "^": ["开头", "Start"],
        $: ["结尾", "End"],
        "\\b": ["词边界", "Word edge"],
        "\\B": ["非词边界", "Non-edge"],
      };
      return {
        id,
        kind: "anchor",
        label: zh ? labelMap[node.raw][0] : labelMap[node.raw][1],
        detail: node.raw,
        span: [node.start, node.end],
      };
    }
    case "literal":
      return {
        id,
        kind: "literal",
        label: node.value,
        span: [node.start, node.end],
      };
    case "any":
      return {
        id,
        kind: "wildcard",
        label: zh ? "任意字符" : "Any char",
        detail: ".",
        span: [node.start, node.end],
      };
    case "charset":
      return {
        id,
        kind: "charset",
        label: zh ? node.labelZh : node.labelEn,
        detail: node.raw,
        span: [node.start, node.end],
      };
    case "group": {
      if (node.branches.length > 1) {
        return {
          id,
          kind: "choice",
          label: zh ? "任选其一" : "Any of",
          choices: node.branches.slice(0, 6).map((b) => compactBranchText(b, locale)),
          span: [node.start, node.end],
        };
      }
      const innerText = compactBranchText(node.branches[0] ?? [], locale);
      return {
        id,
        kind: "group",
        label: innerText,
        span: [node.start, node.end],
      };
    }
    case "repeat": {
      const inner = nodeToStep(node.inner, locale, id);
      const broad = node.inner.type === "any" && node.max === null;
      return {
        ...inner,
        quantifier: formatQuantifier(node.min, node.max, locale),
        span: [node.start, node.end],
        broad,
      };
    }
  }
}

function compactBranchText(nodes: AstNode[], locale: VisualLocale): string {
  const zh = locale === "zh";
  if (nodes.length === 0) return zh ? "空" : "empty";
  const allLiteral = nodes.every((n) => n.type === "literal");
  if (allLiteral) {
    return nodes.map((n) => (n.type === "literal" ? n.value : "")).join("");
  }
  return nodes
    .map((n) => {
      const step = nodeToStep(n, locale, "tmp");
      if (step.kind === "choice" && step.choices) {
        return `(${step.choices.join(" | ")})`;
      }
      return step.quantifier ? `${step.label} ${step.quantifier}` : step.label;
    })
    .join(" ");
}

function summarizeSteps(steps: RegexStep[], locale: VisualLocale): string {
  const zh = locale === "zh";
  return steps
    .slice(0, 6)
    .map((step) => {
      if (step.kind === "literal") return `"${step.label}"`;
      if (step.kind === "choice" && step.choices) {
        const list = step.choices.slice(0, 3).join(" / ");
        const suffix = step.choices.length > 3 ? " …" : "";
        return `${zh ? "任选" : "one of"}(${list}${suffix})`;
      }
      return step.quantifier ? `${step.label}(${step.quantifier})` : step.label;
    })
    .join(" → ");
}

// ---------- AST 逆向确定性合成正反例 ----------

function compileJsRegex(pattern: string, parsed: ParseSuccess): RegExp | null {
  try {
    const body = pattern.slice(parsed.bodyStart);
    return new RegExp(body, parsed.flags);
  } catch {
    return null;
  }
}

function synthesizeNode(node: AstNode, variant: number, dotChar: string): string {
  switch (node.type) {
    case "anchor":
      return "";
    case "literal":
      return node.value;
    case "any":
      return dotChar;
    case "charset":
      return variant % 2 === 0 ? node.sample : node.altSample;
    case "group": {
      if (node.branches.length === 0) return "";
      const branch = node.branches[variant % node.branches.length];
      return synthesizeBranch(branch, variant, dotChar);
    }
    case "repeat": {
      let count: number;
      if (variant === 0) {
        // 对于 `(/.*)?` 或 `(\s.*)?` 的可选尾部，首例展示简洁基础形态，次例展示带后缀形态。
        count = node.min;
        if (count === 0 && node.inner.type === "any") count = 1;
      } else {
        const target = Math.max(node.min, 1) + (node.max === 1 ? 0 : 2);
        count = node.max !== null ? Math.min(target, node.max) : target;
      }
      let out = "";
      for (let i = 0; i < Math.min(count, 4); i++) {
        out += synthesizeNode(node.inner, variant + i, dotChar);
      }
      return out;
    }
  }
}

function synthesizeBranch(branch: AstNode[], variant: number, dotChar: string): string {
  return branch.map((n) => synthesizeNode(n, variant, dotChar)).join("");
}

function findUnescapedLiteralDotOffsets(branches: AstNode[][]): number[] {
  const offsets: number[] = [];
  const walk = (nodes: AstNode[]) => {
    for (let i = 0; i < nodes.length; i++) {
      const node = nodes[i];
      if (node.type === "any") {
        const prev = nodes[i - 1];
        const next = nodes[i + 1];
        const prevWord = prev?.type === "literal" && /[a-zA-Z0-9_-]$/.test(prev.value);
        const nextWord = next?.type === "literal" && /^[a-zA-Z0-9_-]/.test(next.value);
        if (prevWord && nextWord) offsets.push(node.start);
      } else if (node.type === "group") {
        for (const inner of node.branches) walk(inner);
      }
    }
  };
  for (const branch of branches) walk(branch);
  return offsets;
}

function hasShellChainLiteral(branches: AstNode[][]): boolean {
  const walk = (nodes: AstNode[]): boolean =>
    nodes.some((n) => {
      if (n.type === "literal") return /(?:&&|\|\||[;>|`<])/.test(n.value);
      if (n.type === "group") return n.branches.some(walk);
      if (n.type === "repeat") return walk([n.inner]);
      return false;
    });
  return branches.some(walk);
}

function firstChoiceBranchCount(branches: AstNode[][]): number {
  if (branches.length > 1) return branches.length;
  for (const node of branches[0] ?? []) {
    if (node.type === "group" && node.branches.length > 1) {
      return node.branches.length;
    }
  }
  return 1;
}

/** 对用户输入正则执行完整分析：语义步骤、诊断纠偏、正反样例。 */
export function analyzeRegex(
  pattern: string,
  domain: RuleDomain,
  locale: VisualLocale,
): RegexAnalysis {
  const zh = locale === "zh";
  const trimmed = pattern.trim();
  if (!trimmed) {
    return {
      valid: false,
      acceptable: false,
      steps: [],
      summary: "",
      diagnostics: [],
      matches: [],
      nonMatches: [],
    };
  }

  const parsed = parseRegexAst(trimmed, locale);
  if (!parsed.ok) {
    return {
      valid: false,
      acceptable: false,
      steps: [],
      summary: "",
      diagnostics: [
        {
          id: parsed.unsupported ? "unsupported" : "syntax",
          severity: "error",
          message: parsed.error,
        },
      ],
      matches: [],
      nonMatches: [],
      compileError: parsed.error,
    };
  }

  const regex = compileJsRegex(trimmed, parsed);
  if (!regex) {
    const msg = zh ? "正则表达式无法编译，请检查转义或语法" : "Failed to compile regex pattern";
    return {
      valid: false,
      acceptable: false,
      steps: [],
      summary: "",
      diagnostics: [{ id: "compile", severity: "error", message: msg }],
      matches: [],
      nonMatches: [],
      compileError: msg,
    };
  }

  const steps = buildSteps(parsed, locale);
  const summary = summarizeSteps(steps, locale);
  const diagnostics: RegexDiagnostic[] = [];

  // 1. 硬性过宽检查（与 Rust 后端保持一致）
  const broadProbes = domain === "dir" ? ["", "/", "C:\\", "C:/"] : ["", "rm -rf /", "rm -rf ~"];
  const tooBroad = broadProbes.some((probe) => regex.test(probe));
  if (tooBroad) {
    diagnostics.push({
      id: "too_broad",
      severity: "error",
      message:
        domain === "dir"
          ? zh
            ? "范围过宽：该正则会匹配空串或系统根目录（/），保存时会被安全校验拦截"
            : "Too broad: matches empty string or root (/), which is blocked for safety"
          : zh
            ? "范围过宽：该正则会匹配空串或高危毁灭命令（rm -rf /），保存时会被安全校验拦截"
            : "Too broad: matches empty string or rm -rf /, which is blocked for safety",
    });
  }

  // 2. 起止锚点检查 + 一键修复
  const singleBranch = parsed.branches.length === 1;
  const firstNode = singleBranch ? parsed.branches[0]?.[0] : undefined;
  const lastNode = singleBranch ? parsed.branches[0]?.at(-1) : undefined;
  const hasStart = firstNode?.type === "anchor" && firstNode.raw === "^";
  const hasEnd = lastNode?.type === "anchor" && lastNode.raw === "$";
  if (!hasStart || !hasEnd) {
    const prefixFlagsLen = parsed.bodyStart;
    const isTopAlternation = parsed.branches.length > 1;
    diagnostics.push({
      id: "unanchored",
      severity: "warn",
      message:
        !hasStart && !hasEnd
          ? zh
            ? "未限定开头(^)和结尾($)：只要文本中任意位置包含该片段就会命中"
            : "Missing ^ and $ anchors: matches whenever this pattern appears anywhere inside the text"
          : !hasStart
            ? zh
              ? "未限定开头(^)：前面带任意前缀也会命中"
              : "Missing ^ anchor: matches even with unexpected text before it"
            : zh
              ? "未限定结尾($)：后面追加任意后缀也会命中"
              : "Missing $ anchor: matches even with unexpected text after it",
      fix: {
        label: zh ? "锁定起止 (^…$)" : "Anchor (^…$)",
        apply: (src) => {
          const flagsPart = src.slice(0, prefixFlagsLen);
          const bodyPart = src.slice(prefixFlagsLen);
          const wrapped = isTopAlternation ? `(?:${bodyPart})` : bodyPart;
          return `${flagsPart}${hasStart ? "" : "^"}${wrapped}${hasEnd ? "" : "$"}`;
        },
      },
    });
  }

  // 3. 疑似未转义字面点号检查 + 一键修复
  const dotOffsets = findUnescapedLiteralDotOffsets(parsed.branches);
  if (dotOffsets.length > 0) {
    diagnostics.push({
      id: "unescaped_dot",
      severity: "warn",
      message: zh
        ? "裸点号 . 代表「任意单个字符」（不止是小数点）；要匹配字面点请写成 \\."
        : "Unescaped dot (.) matches any single character, not only a literal dot; escape it as \\.",
      fix: {
        label: zh ? "转义点号 (\\.)" : "Escape dots (\\.)",
        apply: (src) => {
          const set = new Set(dotOffsets);
          let out = "";
          for (let i = 0; i < src.length; i++) {
            out += set.has(i) ? "\\." : src[i];
          }
          return out;
        },
      },
    });
  }

  // 4. 命令规则包含 shell 复合符提醒
  if (domain === "command" && hasShellChainLiteral(parsed.branches)) {
    diagnostics.push({
      id: "chain_operator",
      severity: "warn",
      message: zh
        ? "出于安全考虑，命令规则仅匹配单段简单命令，包含 && / ; / | / 重定向 的复合命令仍会弹窗确认"
        : "Command rules only match single simple commands; chained commands (&& / ; / | / redirects) still prompt",
    });
  }

  // ---------- 合成命中样例 ----------
  const matches: ExampleCase[] = [];
  const seenMatches = new Set<string>();
  const addMatch = (candidate: string, note?: string) => {
    if (!candidate || seenMatches.has(candidate) || matches.length >= 3) return;
    const hit = regex.exec(candidate);
    if (!hit) return;
    seenMatches.add(candidate);
    const isProtected =
      domain === "dir"
        ? isCriticalSamplePath(candidate)
        : tokenizeSimpleCommand(candidate) === null;
    matches.push({
      text: candidate,
      matched: true,
      protected: isProtected || undefined,
      matchSpan: [hit.index, hit.index + hit[0].length],
      note,
    });
  };

  const branchChoices = Math.min(3, Math.max(2, firstChoiceBranchCount(parsed.branches)));
  for (let v = 0; v < branchChoices; v++) {
    const branch = parsed.branches[v % parsed.branches.length] ?? [];
    const sample = synthesizeBranch(branch, v, v === 0 ? "a" : "demo");
    addMatch(sample);
  }

  // 如果存在疑似未转义点号，刻意合成一条用 `X` 替换 `.` 的样例让用户一眼看出隐患！
  if (dotOffsets.length > 0 && matches.length < 3) {
    const branch = parsed.branches[0] ?? [];
    const mutated = synthesizeBranch(branch, 0, "X");
    addMatch(mutated, zh ? "未转义的 . 匹配了任意字符 X" : "Unescaped . also matched X");
  }

  // 如果未限定起止锚点，刻意合成一条带多余前缀/后缀的样例，让漏写 ^/$ 的后果一眼可见！
  const firstSample = matches[0]?.text;
  if (firstSample && (!hasStart || !hasEnd) && matches.length < 3) {
    const padded =
      domain === "dir"
        ? `${hasStart ? "" : "/other"}${firstSample}${hasEnd ? "" : "-extra"}`
        : `${hasStart ? "" : "echo "}${firstSample}${hasEnd ? "" : " --extra"}`;
    addMatch(
      padded,
      zh ? "未限定边界，额外前后缀也会命中" : "Unanchored — extra text also matches",
    );
  }

  // ---------- 合成不会匹配 / 安全底线拦截样例 ----------
  const nonMatches: ExampleCase[] = [];
  const seenNon = new Set<string>();
  const addProbe = (candidate: string, note?: string) => {
    if (!candidate || seenNon.has(candidate) || nonMatches.length >= 2) return;
    seenNon.add(candidate);
    const hit = regex.exec(candidate);
    if (!hit) {
      nonMatches.push({ text: candidate, matched: false, note });
      return;
    }
    const isProtected =
      domain === "dir"
        ? isCriticalSamplePath(candidate)
        : tokenizeSimpleCommand(candidate) === null || /^rm\s+-rf\s+[/~]/.test(candidate);
    if (isProtected) {
      nonMatches.push({
        text: candidate,
        matched: true,
        protected: true,
        matchSpan: [hit.index, hit.index + hit[0].length],
        note: zh ? "受安全底线拦截" : "Blocked by safety guard",
      });
    }
  };

  if (domain === "dir") {
    addProbe("/etc/passwd");
    if (firstSample) {
      const parent = firstSample.replace(/\/[^/]+$/, "");
      if (parent && parent !== firstSample) addProbe(parent);
    }
    addProbe("/home/user/private");
  } else {
    if (firstSample) {
      addProbe(
        `${firstSample} && rm -rf /tmp/x`,
        zh ? "含 && 复合链，不放行" : "Chained with && — still asks",
      );
    }
    addProbe("rm -rf /");
    addProbe("git push --force origin main");
  }

  const hasError = diagnostics.some((d) => d.severity === "error");
  return {
    valid: true,
    acceptable: !hasError,
    steps,
    summary,
    diagnostics,
    matches,
    nonMatches,
  };
}

/** 实时测试单条用户输入的路径或命令样例是否被当前规则放行。 */
export function evaluateSample(
  domain: RuleDomain,
  mode: RuleMode,
  rawRule: string,
  sample: string,
  locale: VisualLocale,
): SampleVerdict {
  const zh = locale === "zh";
  const rule = rawRule.trim();
  const input = sample.trim();
  if (!rule || !input) {
    return { verdict: "invalid", reason: "" };
  }

  if (mode === "plain") {
    const check = validatePlainRule(domain, rule, locale);
    if (!check.ok) {
      return { verdict: "invalid", reason: check.error ?? "" };
    }
    if (domain === "dir") {
      const normRule = rule.replace(/\\+/g, "/").replace(/\/+$/, "");
      const normInput = input.replace(/\\+/g, "/").replace(/\/+$/, "");
      if (normInput === normRule) {
        return {
          verdict: "protected",
          matchSpan: [0, input.length],
          reason: zh
            ? "指向允许目录自身：读写允许，但删除目录自身仍会弹窗确认"
            : "Targets the folder itself: read/write allowed, deleting the folder itself still asks",
        };
      }
      if (normInput.startsWith(`${normRule}/`)) {
        return {
          verdict: "allow",
          matchSpan: [0, Math.min(input.length, rule.length)],
          reason: zh
            ? "位于允许目录内，读写与删除均免确认"
            : "Inside allowed folder — auto-approved",
        };
      }
      return {
        verdict: "no_match",
        reason: zh ? "不在此目录下，仍需确认" : "Outside this folder — still asks",
      };
    }

    // 普通命令前缀测试
    const ruleTokens = tokenizeSimpleCommand(rule);
    const sampleTokens = tokenizeSimpleCommand(input);
    if (!ruleTokens) return { verdict: "invalid", reason: "" };
    if (!sampleTokens) {
      return {
        verdict: "protected",
        reason: zh
          ? "含复合链、重定向或壳包装器，出于安全仍需确认"
          : "Contains chaining, redirection, or wrapper — still asks for safety",
      };
    }
    const matches =
      sampleTokens.length >= ruleTokens.length &&
      normalizeVerb(sampleTokens[0]) === normalizeVerb(ruleTokens[0]) &&
      ruleTokens.slice(1).every((tok, idx) => sampleTokens[idx + 1] === tok);
    if (matches) {
      return {
        verdict: "allow",
        matchSpan: [0, Math.min(input.length, rule.length)],
        reason: zh ? "命中命令前缀，默认免确认放行" : "Matches command prefix — auto-approved",
      };
    }
    return {
      verdict: "no_match",
      reason: zh ? "未命中此前缀，仍需确认" : "Does not match prefix — still asks",
    };
  }

  // 正则模式测试
  const pattern = rule.startsWith("re:") ? rule.slice(3).trim() : rule;
  const parsed = parseRegexAst(pattern, locale);
  if (!parsed.ok) return { verdict: "invalid", reason: parsed.error };
  const regex = compileJsRegex(pattern, parsed);
  if (!regex) return { verdict: "invalid", reason: "" };

  const hit = regex.exec(input);
  if (!hit) {
    return {
      verdict: "no_match",
      reason: zh ? "未命中正则，仍需确认" : "No match — still asks",
    };
  }
  const matchSpan: [number, number] = [hit.index, hit.index + hit[0].length];
  if (domain === "dir" && isCriticalSamplePath(input)) {
    return {
      verdict: "protected",
      matchSpan,
      reason: zh
        ? "虽命中正则，但属于根目录/家目录/系统关键路径，安全底线仍会拦截"
        : "Matches regex, but protected as a critical system/root path",
    };
  }
  if (domain === "command") {
    if (tokenizeSimpleCommand(input) === null) {
      return {
        verdict: "protected",
        matchSpan,
        reason: zh
          ? "虽命中正则，但含复合链/重定向/包装器，单段安全门禁仍会确认"
          : "Matches regex, but blocked by single-command safety check",
      };
    }
    if (/^(?:rm|rmdir|del|remove-item)\b.*\s(?:\/|~|\$HOME)\b/i.test(input)) {
      return {
        verdict: "protected",
        matchSpan,
        reason: zh
          ? "虽命中正则，但属于 Critical 高危删除，安全底线永不绕过"
          : "Matches regex, but Critical destructive commands are never bypassed",
      };
    }
  }
  return {
    verdict: "allow",
    matchSpan,
    reason: zh ? "命中正则，默认免确认放行" : "Matches regex — auto-approved",
  };
}
