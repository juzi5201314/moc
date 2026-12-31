//! 多家族离线精确分词计数引擎（移植自 MIT 协议的 `oh-my-pi` `utok` 与 `ctok`）。
//!
//! 所有词表均经 zstd 压缩并编译期内嵌，首次按需解压到进程级 `LazyLock` 缓存，
//! 运行期零网络、零磁盘、零外部 tokenizer 依赖。
//!
//! 覆盖 6 大主流模型家族：
//! - OpenAI：`O200kBase`（GPT-4o / o1..o4 / GPT-4.1 / GPT-5+，也是未知模型默认回退）与 `Cl100kBase`（GPT-3.5 / GPT-4）
//! - Anthropic Claude：`ClaudeV3` / `ClaudeV47` / `ClaudeV5` / `ClaudeV5Sonnet`（基于 ctok 计数重建）
//! - Qwen：`Qwen3`（248k 词表 + NFC 规范化）
//! - DeepSeek：`DeepSeekV3`（V3 / V3.1 / V3.2 / R1 / V4 三阶段预分词 + BPE）
//! - Kimi：`KimiK2`（K2 / K2.5 / K3 163k 词表）
//! - GLM：`Glm5`（GLM-5.x 精确 / GLM-4.x 超集近似）

mod bpe;
mod claude;
mod pretoken;
mod scan;
mod tables;

/// 回收超过空闲时长的分词词表缓存，供空闲后台回收任务按需调用。
pub fn trim_idle() {
    tables::trim_idle();
    claude::trim_idle();
}

/// 词表家族标识。可廉价 `Copy`；词表数据存放在按需初始化的有界缓存中。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Encoding {
    /// GPT-4o / GPT-4.1 / o-series / GPT-5+，同时作为未知模型家族的默认回退。
    #[default]
    O200kBase,
    /// GPT-3.5 / 早期 GPT-4。
    Cl100kBase,
    /// Claude 3 至 Opus 4.6 及 5 代之前的所有非 Opus 型号。
    ClaudeV3,
    /// Claude Opus 4.7–4.9。
    ClaudeV47,
    /// Claude Opus 5+。
    ClaudeV5,
    /// Claude Sonnet / Fable / Mythos 5+ 及 Haiku 5.5+。
    ClaudeV5Sonnet,
    /// Qwen 3 / 3.5+（248,044 词表 + NFC）。
    Qwen3,
    /// DeepSeek V3 / V3.1 / V3.2 / R1 / V4。
    DeepSeekV3,
    /// Kimi K2 / K2.5 / K3。
    KimiK2,
    /// GLM-5.x（精确）与 GLM-4.x（ID 保序超集近似）。
    Glm5,
}

impl Encoding {
    /// 按模型选择器或裸模型名解析对应的离线词表家族；未识别模型回退到 `O200kBase`。
    ///
    /// 支持常见写法：`provider/model:thinking`、`fusion:p/a+p/b`、网关前缀（如 `openrouter/anthropic/claude-opus-4.7`）、
    /// Bedrock 前缀（如 `us.anthropic.claude-opus-4-7-v1:0`）等。
    pub fn for_model(selector_or_id: &str) -> Self {
        let bare = normalize_model_name(selector_or_id);
        if bare.is_empty() {
            return Self::O200kBase;
        }
        if bare.contains("claude") {
            return resolve_claude(&bare);
        }
        if bare.contains("deepseek") {
            return Self::DeepSeekV3;
        }
        if bare.contains("kimi") {
            return Self::KimiK2;
        }
        if bare.contains("qwen") {
            return Self::Qwen3;
        }
        if bare.contains("glm") {
            return Self::Glm5;
        }
        if let Some(rest) = bare.strip_prefix("gpt-")
            && let Some(ver) = parse_version_prefix(rest)
        {
            if ver >= (5, 0) || rest.starts_with("4o") || ver >= (4, 1) {
                return Self::O200kBase;
            }
            if ver >= (3, 5) {
                return Self::Cl100kBase;
            }
        }
        Self::O200kBase
    }

    /// 计算纯文本内容的 token 数（`encode_ordinary` 语义：不含 special tokens 与消息帧头）。
    ///
    /// 空字符串恒返回 `0`，保证片段累加语义无额外帧偏置。
    pub fn count(self, text: &str) -> u64 {
        if text.is_empty() {
            return 0;
        }
        let n = match self {
            Self::ClaudeV3 => claude::content_token_count(text, claude::Family::V3),
            Self::ClaudeV47 => claude::content_token_count(text, claude::Family::V47),
            Self::ClaudeV5 => claude::content_token_count(text, claude::Family::V5),
            Self::ClaudeV5Sonnet => claude::content_token_count(text, claude::Family::V5Sonnet),
            _ => tables::bpe_for(self).count(text),
        };
        u64::from(n)
    }

    /// 返回文本的 BPE token ID 序列。Claude 家族基于计数重建，无 token ID 序列，返回 `None`。
    pub fn encode(self, text: &str) -> Option<Vec<u32>> {
        match self {
            Self::ClaudeV3 | Self::ClaudeV47 | Self::ClaudeV5 | Self::ClaudeV5Sonnet => None,
            _ => Some(tables::bpe_for(self).encode(text)),
        }
    }

    /// 返回 `text` 中按 UTF-8 字符边界截断、token 数不超过 `token_budget` 的最长前缀。
    ///
    /// 采用倍增探测上界 + 字符边界二分查找：当对大段文本只保留少量 token 时，
    /// 不会扫描超出 `~2 × 目标字节` 之后的尾部内容。
    pub fn prefix_within_tokens(self, text: &str, token_budget: u64) -> &str {
        if text.is_empty() || token_budget == 0 {
            return "";
        }
        // 倍增找到第一个超出预算（或到达文本末尾）的上界，避免对超大字符串做全量分词。
        let mut lo = 0usize;
        let mut probe = (token_budget as usize).saturating_mul(6).max(32);
        let hi = loop {
            let bound = floor_char_boundary(text, probe.min(text.len()));
            if self.count(&text[..bound]) <= token_budget {
                lo = bound;
                if bound == text.len() {
                    return text;
                }
                probe = probe.saturating_mul(2).max(bound + 32);
            } else {
                break bound;
            }
        };

        // 在 `(lo, hi)` 内沿 UTF-8 字符边界二分，保持不变量：`count(&text[..lo]) <= token_budget`。
        let mut left = lo;
        let mut right = hi;
        while left < right {
            let mid_raw = left + (right - left).div_ceil(2);
            let mut mid = floor_char_boundary(text, mid_raw);
            if mid == left {
                // `mid_raw` 落在 `left` 所在多字节字符内部；向前推进到下一个字符边界。
                mid = next_char_boundary(text, left);
                if mid >= right {
                    break;
                }
            }
            if self.count(&text[..mid]) <= token_budget {
                left = mid;
            } else {
                right = prev_char_boundary(text, mid);
            }
        }
        &text[..left]
    }

    /// 返回 `text` 中按 UTF-8 字符边界截断、token 数不超过 `token_budget` 的最长后缀。
    pub fn suffix_within_tokens(self, text: &str, token_budget: u64) -> &str {
        if text.is_empty() || token_budget == 0 {
            return "";
        }
        let len = text.len();
        let mut best_start = len;
        let mut probe = (token_budget as usize).saturating_mul(6).max(32);
        let lo = loop {
            let start = ceil_char_boundary(text, len.saturating_sub(probe));
            if self.count(&text[start..]) <= token_budget {
                best_start = start;
                if start == 0 {
                    return text;
                }
                probe = probe.saturating_mul(2).max(len - start + 32);
            } else {
                break start;
            }
        };

        let mut left = lo;
        let mut right = best_start;
        while left < right {
            let mid_raw = left + (right - left) / 2;
            let mut mid = ceil_char_boundary(text, mid_raw);
            if mid == right {
                mid = prev_char_boundary(text, right);
                if mid <= left {
                    break;
                }
            }
            if self.count(&text[mid..]) <= token_budget {
                right = mid;
            } else {
                left = next_char_boundary(text, mid);
            }
        }
        &text[right..]
    }
}

/// 不超过 `index` 的最大合法 UTF-8 字符边界。
#[inline]
pub(crate) fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// 不小于 `index` 的最小合法 UTF-8 字符边界。
#[inline]
fn ceil_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[inline]
fn next_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index + 1;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[inline]
fn prev_char_boundary(s: &str, index: usize) -> usize {
    if index == 0 {
        return 0;
    }
    let mut i = index - 1;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// 提取小写裸模型名：处理 `fusion:`、`provider/model`、思考等级后缀及常见 Bedrock 前缀。
fn normalize_model_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let lead = trimmed
        .strip_prefix("fusion:")
        .and_then(|rest| rest.split('+').next())
        .unwrap_or(trimmed);
    let tail = lead.rsplit('/').next().unwrap_or(lead);
    // 去掉末尾思考等级（`:off`..`:max`）或 Bedrock 版本号（`:0`），保留如 `qwen3:8b`。
    let without_suffix = match tail.rsplit_once(':') {
        Some((head, suffix))
            if matches!(
                suffix.to_ascii_lowercase().as_str(),
                "off"
                    | "minimal"
                    | "low"
                    | "medium"
                    | "high"
                    | "xhigh"
                    | "max"
                    | "persistent"
                    | "0"
            ) =>
        {
            head
        }
        _ => tail,
    };
    let lower = without_suffix.to_ascii_lowercase();
    // 剥离 Bedrock 区域/厂商点分前缀（如 `us.anthropic.claude-...`）。
    let mut s = lower.as_str();
    for prefix in ["us.", "eu.", "ap.", "global."] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
        }
    }
    for vendor in [
        "anthropic.",
        "openai.",
        "deepseek.",
        "qwen.",
        "moonshot.",
        "zhipu.",
    ] {
        if let Some(rest) = s.strip_prefix(vendor) {
            s = rest;
        }
    }
    s.to_owned()
}

/// 解析 Claude 型号与代际版本（兼容 `claude-opus-4-7`、`claude-opus-4.7`、`claude-4-7-opus` 等写法）。
fn resolve_claude(bare: &str) -> Encoding {
    let version = extract_claude_version(bare);
    if bare.contains("opus") {
        return match version {
            Some(v) if v >= (5, 0) => Encoding::ClaudeV5,
            Some(v) if v >= (4, 7) => Encoding::ClaudeV47,
            _ => Encoding::ClaudeV3,
        };
    }
    if bare.contains("sonnet") || bare.contains("fable") || bare.contains("mythos") {
        return match version {
            Some(v) if v >= (5, 0) => Encoding::ClaudeV5Sonnet,
            _ => Encoding::ClaudeV3,
        };
    }
    if bare.contains("haiku") {
        return match version {
            Some(v) if v >= (5, 5) => Encoding::ClaudeV5Sonnet,
            _ => Encoding::ClaudeV3,
        };
    }
    Encoding::ClaudeV3
}

/// 从 Claude 模型名中提取 `(major, minor)` 版本号（忽略 8 位日期戳如 `20250514`）。
fn extract_claude_version(bare: &str) -> Option<(u32, u32)> {
    let bytes = bare.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let at_sep = i == 0 || matches!(bytes[i - 1], b'-' | b'_' | b'.');
        if at_sep && bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let major_str = &bare[start..i];
            // 跳过日期戳（>= 4 位数字）和 `v1` 等无关后缀。
            if major_str.len() <= 2
                && let Ok(major) = major_str.parse::<u32>()
            {
                let minor = if i < bytes.len() && matches!(bytes[i], b'.' | b'-') {
                    let m_start = i + 1;
                    let mut m_end = m_start;
                    while m_end < bytes.len() && bytes[m_end].is_ascii_digit() {
                        m_end += 1;
                    }
                    let m_str = &bare[m_start..m_end];
                    if !m_str.is_empty() && m_str.len() <= 2 {
                        m_str.parse::<u32>().unwrap_or(0)
                    } else {
                        0
                    }
                } else {
                    0
                };
                return Some((major, minor));
            }
        } else {
            i += 1;
        }
    }
    None
}

/// 从数字开头片段解析 `(major, minor)`（如 `"4.1-mini"` → `(4, 1)`，`"5-codex"` → `(5, 0)`）。
fn parse_version_prefix(s: &str) -> Option<(u32, u32)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 2 {
        return None;
    }
    let major = s[..i].parse::<u32>().ok()?;
    let minor = if i < bytes.len() && bytes[i] == b'.' {
        let m_start = i + 1;
        let mut m_end = m_start;
        while m_end < bytes.len() && bytes[m_end].is_ascii_digit() {
            m_end += 1;
        }
        if m_end > m_start && m_end - m_start <= 2 {
            s[m_start..m_end].parse::<u32>().unwrap_or(0)
        } else {
            0
        }
    } else {
        0
    };
    Some((major, minor))
}

#[cfg(test)]
mod tests {
    use super::Encoding;

    #[test]
    fn model_resolution_covers_all_six_families() {
        assert_eq!(
            Encoding::for_model("openai/gpt-5.4:high"),
            Encoding::O200kBase
        );
        assert_eq!(
            Encoding::for_model("openai/gpt-4o-mini"),
            Encoding::O200kBase
        );
        assert_eq!(Encoding::for_model("openai/gpt-4.1"), Encoding::O200kBase);
        assert_eq!(
            Encoding::for_model("openai/gpt-4-turbo"),
            Encoding::Cl100kBase
        );
        assert_eq!(Encoding::for_model("gpt-3.5-turbo"), Encoding::Cl100kBase);

        assert_eq!(
            Encoding::for_model("anthropic/claude-sonnet-4-6"),
            Encoding::ClaudeV3
        );
        assert_eq!(
            Encoding::for_model("anthropic/claude-opus-4-6"),
            Encoding::ClaudeV3
        );
        assert_eq!(
            Encoding::for_model("anthropic/claude-opus-4-7"),
            Encoding::ClaudeV47
        );
        assert_eq!(
            Encoding::for_model("us.anthropic.claude-opus-4-7-v1:0"),
            Encoding::ClaudeV47
        );
        assert_eq!(
            Encoding::for_model("anthropic/claude-opus-5"),
            Encoding::ClaudeV5
        );
        assert_eq!(
            Encoding::for_model("anthropic/claude-sonnet-5"),
            Encoding::ClaudeV5Sonnet
        );
        assert_eq!(
            Encoding::for_model("anthropic/claude-haiku-5.5"),
            Encoding::ClaudeV5Sonnet
        );
        assert_eq!(
            Encoding::for_model("anthropic/claude-haiku-4.5"),
            Encoding::ClaudeV3
        );

        assert_eq!(
            Encoding::for_model("deepseek/deepseek-reasoner"),
            Encoding::DeepSeekV3
        );
        assert_eq!(Encoding::for_model("qwen/qwen3.5-plus"), Encoding::Qwen3);
        assert_eq!(Encoding::for_model("ollama/qwen3:8b"), Encoding::Qwen3);
        assert_eq!(Encoding::for_model("moonshot/kimi-k2.5"), Encoding::KimiK2);
        assert_eq!(Encoding::for_model("zhipu/glm-5"), Encoding::Glm5);
        assert_eq!(
            Encoding::for_model("fusion:deepseek/deepseek-chat+openai/gpt-5"),
            Encoding::DeepSeekV3
        );
        assert_eq!(
            Encoding::for_model("google/gemini-2.5-pro"),
            Encoding::O200kBase
        );
    }

    #[test]
    fn all_six_families_match_reference_fixture_counts() {
        let english = "Hello, World! It's a test. We'll see; don't worry, y'all've been warned.";
        let cjk = "东京は日本の首都であり、世界で最も人口の多い都市圏の一つです。深度求索发布了新一代基座模型。";

        assert_eq!(Encoding::O200kBase.count(""), 0);
        assert_eq!(Encoding::O200kBase.count(english), 20);
        assert_eq!(Encoding::O200kBase.count(cjk), 38);

        assert_eq!(Encoding::Cl100kBase.count(english), 23);
        assert_eq!(Encoding::Cl100kBase.count(cjk), 47);

        assert_eq!(Encoding::Qwen3.count(english), 23);
        assert_eq!(Encoding::Qwen3.count(cjk), 26);

        assert_eq!(Encoding::DeepSeekV3.count(english), 23);
        assert_eq!(Encoding::DeepSeekV3.count(cjk), 28);

        assert_eq!(Encoding::KimiK2.count(english), 20);
        assert_eq!(Encoding::KimiK2.count(cjk), 31);

        assert_eq!(Encoding::Glm5.count(english), 23);
        assert_eq!(Encoding::Glm5.count(cjk), 30);

        // Claude：参考 fixture 为 message_token_count，扣除帧开销（v3:7, v4.7:11, v5:6）即 content 计数。
        assert_eq!(Encoding::ClaudeV3.count(""), 0);
        assert_eq!(Encoding::ClaudeV3.count("hello, world"), 10 - 7);
        assert_eq!(Encoding::ClaudeV47.count("hello, world"), 15 - 11);
        assert_eq!(Encoding::ClaudeV5.count("hello, world"), 10 - 6);
        assert_eq!(Encoding::ClaudeV3.count("中文文本处理测试"), 16 - 7);
        assert_eq!(Encoding::ClaudeV47.count("中文文本处理测试"), 20 - 11);
        assert_eq!(Encoding::ClaudeV5.count("中文文本处理测试"), 14 - 6);
    }

    #[test]
    fn prefix_and_suffix_within_tokens_respect_budget_and_utf8_boundaries() {
        let mixed = "深度求索 DeepSeek-V3 与 Claude Opus 4.7 混合测试 😀🚀 1234567890 ".repeat(40);
        for enc in [
            Encoding::O200kBase,
            Encoding::ClaudeV47,
            Encoding::DeepSeekV3,
            Encoding::Qwen3,
        ] {
            let budget = 25;
            let prefix = enc.prefix_within_tokens(&mixed, budget);
            assert!(!prefix.is_empty());
            assert!(prefix.len() < mixed.len());
            assert!(
                enc.count(prefix) <= budget,
                "{enc:?} prefix exceeded budget"
            );

            let suffix = enc.suffix_within_tokens(&mixed, budget);
            assert!(!suffix.is_empty());
            assert!(suffix.len() < mixed.len());
            assert!(
                enc.count(suffix) <= budget,
                "{enc:?} suffix exceeded budget"
            );
        }
    }
}
