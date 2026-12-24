use super::JobConfig;
use super::OutputConfig;
use moc_i18n::t;
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolsConfig {
    /// 标准模式一次模型工具批次中允许同时执行的只读工具数量。
    pub max_concurrent_calls: usize,
    pub output: OutputConfig,
    pub bash: BashConfig,
    pub read: ReadConfig,
    pub edit: EditConfig,
    pub write: WriteConfig,
    pub grep: GrepConfig,
    pub find: FindConfig,
    pub todo: TodoConfig,
    pub job: JobConfig,
    pub ptc: PtcConfig,
    pub browser: BrowserToolConfig,
    pub report: ReportToolConfig,
}

pub(in super::super) fn validate_tools(
    config: &ToolsConfig,
) -> Result<(), crate::error::CoreError> {
    if config.max_concurrent_calls == 0 {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_max_concurrent_positive").into_owned(),
        ));
    }
    let read = &config.read;
    if [
        read.large_file_bytes,
        read.large_page_bytes,
        read.chunk_bytes,
        read.file_budget_bytes,
        read.prompt_budget_bytes,
    ]
    .contains(&0)
    {
        return Err(crate::error::CoreError::Config(
            t!("core.err.read_budget_positive").into_owned(),
        ));
    }
    if config.bash.shell.chars().any(char::is_control) {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_bash_shell_invalid").into_owned(),
        ));
    }
    if config.bash.monitored_timeout_secs == 0
        || config.bash.stall_after_secs == 0
        || config.bash.max_timeout_secs == 0
        || config.bash.max_output_bytes == 0
        || config.bash.persistent_log_bytes == 0
        || config.bash.monitored_timeout_secs > config.bash.max_timeout_secs
    {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_bash_invalid").into_owned(),
        ));
    }
    let todo = &config.todo;
    if todo.reminders_after == 0 || todo.reminders_max_interval < todo.reminders_after {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_todo_interval").into_owned(),
        ));
    }
    config
        .bash
        .limits
        .validate()
        .map_err(crate::error::CoreError::Config)?;
    validate_browser(&config.browser)?;
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PtcConfig {
    pub default_timeout_secs: u64,
    pub max_timeout_secs: u64,
    pub memory_limit_bytes: usize,
    pub max_output_bytes: usize,
    pub max_concurrent_calls: usize,
    pub max_result_bytes: usize,
    pub max_pending_calls: usize,
    pub max_total_calls: usize,
    pub max_concurrent_runs: usize,
    pub host_idle_timeout_secs: u64,
    pub max_state_bytes: usize,
}

impl Default for PtcConfig {
    fn default() -> Self {
        Self {
            default_timeout_secs: 300,
            max_timeout_secs: 1800,
            memory_limit_bytes: 128 * 1024 * 1024,
            max_output_bytes: 4 * 1024 * 1024,
            max_concurrent_calls: 16,
            max_result_bytes: 16 * 1024 * 1024,
            max_pending_calls: 256,
            max_total_calls: 1000,
            max_concurrent_runs: 16,
            host_idle_timeout_secs: 600,
            max_state_bytes: 16 * 1024 * 1024,
        }
    }
}

pub(in super::super) fn validate_ptc(config: &PtcConfig) -> Result<(), crate::error::CoreError> {
    let fail = |field: &str, reason: &str| {
        crate::error::CoreError::Config(
            t!("core.err.ptc_field_err", field = field, reason = reason).into_owned(),
        )
    };
    if config.default_timeout_secs == 0 || config.default_timeout_secs > config.max_timeout_secs {
        return Err(fail(
            "default_timeout_secs",
            &t!("core.err.ptc_default_timeout"),
        ));
    }
    if config.max_timeout_secs == 0 {
        return Err(fail("max_timeout_secs", &t!("core.err.ptc_positive")));
    }
    // `Instant + Duration` 在超过平台可表示范围时会 panic，配置加载阶段直接拒绝。
    const MAX_INSTANT_SECS: u64 = u64::MAX / 1_000_000_000;
    if config.max_timeout_secs > MAX_INSTANT_SECS {
        return Err(fail("max_timeout_secs", &t!("core.err.ptc_time_range")));
    }
    if config.max_concurrent_calls == 0 {
        return Err(fail("max_concurrent_calls", &t!("core.err.ptc_positive")));
    }
    if config.max_pending_calls < config.max_concurrent_calls || config.max_pending_calls > 65536 {
        return Err(fail("max_pending_calls", &t!("core.err.ptc_pending_range")));
    }
    if config.max_total_calls == 0 || config.max_total_calls > 1_000_000 {
        return Err(fail("max_total_calls", &t!("core.err.ptc_total_range")));
    }
    if config.max_concurrent_runs == 0 {
        return Err(fail("max_concurrent_runs", &t!("core.err.ptc_positive")));
    }
    if config.host_idle_timeout_secs == 0 {
        return Err(fail("host_idle_timeout_secs", &t!("core.err.ptc_positive")));
    }
    if config.host_idle_timeout_secs > MAX_INSTANT_SECS {
        return Err(fail(
            "host_idle_timeout_secs",
            &t!("core.err.ptc_time_range"),
        ));
    }
    if !(8 * 1024 * 1024..=u32::MAX as usize).contains(&config.memory_limit_bytes) {
        return Err(fail("memory_limit_bytes", &t!("core.err.ptc_memory_range")));
    }
    for (name, value) in [
        ("max_output_bytes", config.max_output_bytes),
        ("max_result_bytes", config.max_result_bytes),
        ("max_state_bytes", config.max_state_bytes),
    ] {
        if value == 0 || value > config.memory_limit_bytes {
            return Err(fail(name, &t!("core.err.ptc_under_memory")));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BashConfig {
    /// 执行 bash 工具与手动 `!command` 的 shell；空或 `"auto"` 表示自动探测。
    pub shell: String,
    pub foreground_after_secs: u64,
    pub monitored_timeout_secs: u64,
    /// 连续无输出或重复输出达到该时长后提醒任务可能停滞。
    pub stall_after_secs: u64,
    pub max_timeout_secs: u64,
    pub max_output_bytes: u64,
    pub persistent_log_bytes: u64,
    /// 开启后，纯读/搜/列工作区文件的 bash 命令自动转发至 read/grep/find 执行，
    /// 写/改命令被拒并提示改用 edit/write；关闭后完全不做此类检查。
    pub prefer_builtin: bool,
    /// 开启后，执行前做方言感知的语法陷阱硬拒（PowerShell `\"` 断串、POSIX 空变量拼根）
    /// 与破坏性删除语义分析（Windows/PowerShell/Cmd/POSIX 盘根、系统目录、工作区外与动态目标）。
    pub safety_guard: bool,
    pub deny_patterns: Vec<String>,
    /// 每条 bash 的资源上限；默认关闭。
    pub limits: crate::limits::BashLimitsConfig,
}

/// 默认双向 `rm` 递归强制删除正则（与 `defaults.toml` 首两条规则逐字符一致）。
/// 供语义护栏仅对默认 `rm` 规则按已审查字节跨度去重，不压制用户自定义规则。
pub(crate) const DEFAULT_RM_DENY_PATTERNS: [&str; 2] = [
    r#"(?i)\brm\b[^;&|\n]*?(?:-[a-z]*(?:r[a-z]*f|f[a-z]*r)[a-z]*|(?:-[a-z]*r[a-z]*|--recursive)[^;&|\n]*?\s+(?:-[a-z]*f[a-z]*|--force)\b|(?:-[a-z]*f[a-z]*|--force)[^;&|\n]*?\s+(?:-[a-z]*r[a-z]*|--recursive)\b)[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)"#,
    r#"(?i)\brm\b[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)[^;&|\n]*?(?:-[a-z]*(?:r[a-z]*f|f[a-z]*r)[a-z]*|(?:-[a-z]*r[a-z]*|--recursive)[^;&|\n]*?\s+(?:-[a-z]*f[a-z]*|--force)\b|(?:-[a-z]*f[a-z]*|--force)[^;&|\n]*?\s+(?:-[a-z]*r[a-z]*|--recursive)\b)"#,
];

impl BashConfig {
    /// 经已公开的 `BashConfig` 透出默认 `rm` 正则，避免为单常量扩改 `config/mod.rs`。
    pub(crate) const DEFAULT_RM_DENY_PATTERNS: [&str; 2] = DEFAULT_RM_DENY_PATTERNS;
}

fn default_bash_deny_patterns() -> Vec<String> {
    // 与 defaults.toml 中的 deny_patterns 保持一致：动词本身不拦，拦“作用于整个
    // 文件环境（/、~、$HOME、顶层系统目录及其一级子项）”的组合与必然毁灭性的命令；
    // Windows/PowerShell 常规删除动词（rd/rmdir/del/erase/Remove-Item/ri）改由
    // safety_guard 按路径分级处理，避免工作区内常规删除引发弹窗疲劳。
    vec![
        // 递归删除作用于整个文件环境；rm 标志可前可后，支持长短选项混写。
        DEFAULT_RM_DENY_PATTERNS[0].into(),
        DEFAULT_RM_DENY_PATTERNS[1].into(),
        // find 对整个环境 -delete / -exec rm / 管道进 xargs rm。
        r#"(?i)\bfind\b[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)[^;&|\n]*(?:-delete\b|-exec(?:dir)?[^;&|\n]*\brm\b)"#.into(),
        r#"(?i)\bfind\b[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)[^;&\n]*\|\s*xargs[^;&|\n]*\brm\b"#.into(),
        // chmod/chown/chgrp 递归作用于整个环境。
        r#"(?i)\b(?:chmod|chown|chgrp)\s+[^;&|\n]*-[a-z]*r[a-z]*\s[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)"#.into(),
        // fork 炸弹。
        r":\(\)\s*\{\s*:\|\s*:\s*&\s*\};:".into(),
        // 格式化或覆写块设备与分区表。
        r#"(?i)\b(?:mkfs(?:\.[\w-]+)?|mke2fs|mkdosfs|mkntfs|mkexfatfs|mkudffs|mkhfs|mkswap)\b"#.into(),
        r"(?i)\bdd\s+.*of=/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)".into(),
        r"(?i)(?:>\s*|\btee\b[^;&|\n]*?)/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)".into(),
        r"(?i)\b(?:cp|mv|install|rsync)\s+\S+\s+[^;&|\n]*/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)".into(),
        r"(?i)\btar\s+[^;&|\n]*-[a-z]*c[a-z]*f[a-z]*\s*/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)".into(),
        r"(?i)\bshred\b[^;&|\n]*/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)".into(),
        r"(?i)\bwipefs\b[^;&|\n]*(?:-a\b|--all\b)".into(),
        r"(?i)\b(?:fdisk|sfdisk)\s+/dev/|\bparted\s+(?:-\S+\s+)*/dev/\S+\s+(?:mklabel|mkpart|rm|move|resize|rescue|set)\b|\bsgdisk\b[^;&|\n]*(?:-Z\b|--zap-all\b)".into(),
        // 覆写关键系统账户/引导文件。
        r"(?i)(?:>\s*|\btee\b[^;&|\n]*?)/etc/(?:passwd|shadow|sudoers|gshadow|fstab)\b".into(),
        // 命令位置的关机/磁盘破坏动词；分隔符锚定避免误伤 clang-format 等命令名。
        r#"(?i)(?:^|[;&|`'"({\n])\s*(?:(?:sudo|doas|pkexec|run0|busybox)\s+)?(?:shutdown|reboot|halt|poweroff|diskpart|stop-computer|restart-computer|clear-disk|initialize-disk|remove-partition|format-volume)\b"#.into(),
        // Windows 磁盘格式化命令 format（要求同行后跟盘符、/开关或 UNC 卷路径，避免误伤 JS/JSON 字段）。
        r#"(?i)(?:^|[;&|`'"({\n])[ \t]*(?:(?:sudo|doas|pkexec|run0|busybox)[ \t]+)?format(?:\.(?:com|exe))?[ \t]+['"]?(?:[a-z]:|/[a-z]|\\\\)"#.into(),
        r"(?i)\bsystemctl\s+[^;&|\n]*\b(?:halt|poweroff|reboot|kexec|soft-reboot)\b".into(),
        // 销毁存储卷、系统账户、防火墙规则、swap、cron。
        r"(?i)\b(?:lvremove|vgremove|pvremove|userdel|groupdel|deluser|delgroup)\b|\bcryptsetup\s+(?:luksFormat|luksErase|erase|reencrypt)\b|\bzpool\s+(?:destroy|labelclear)\b|\bzfs\s+destroy\b[^;&|\n]*-[a-z]*r[a-z]*".into(),
        r"(?i)\bip6?tables\b[^;&|\n]*-F\b|\bnft\s+flush\b|\bswapoff\s+[^;&|\n]*-a\b|\bcrontab\s+-[a-z]*r".into(),
        // 向全部进程发信号。
        r#"\b(?:kill|skill)\b[^;&|\n]*\s-1\s*(?:[;&|]|$)|\bpkill\s+[^;&|\n]*-f\s*['"]?\.['"]?\s*(?:[;&|]|$)"#.into(),
    ]
}

impl Default for BashConfig {
    fn default() -> Self {
        Self {
            shell: "auto".into(),
            foreground_after_secs: 60,
            monitored_timeout_secs: 600,
            stall_after_secs: 120,
            max_timeout_secs: 3600,
            max_output_bytes: 16 * 1024 * 1024,
            persistent_log_bytes: 16 * 1024 * 1024,
            prefer_builtin: true,
            safety_guard: true,
            deny_patterns: default_bash_deny_patterns(),
            limits: crate::limits::BashLimitsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReadConfig {
    pub default_limit: usize,
    pub max_bytes: usize,
    pub line_max_bytes: usize,
    pub large_file_bytes: usize,
    pub large_page_bytes: usize,
    pub chunk_bytes: usize,
    pub file_budget_bytes: usize,
    pub prompt_budget_bytes: usize,
}

impl Default for ReadConfig {
    fn default() -> Self {
        Self {
            default_limit: 300,
            max_bytes: 262_144,
            line_max_bytes: 4_096,
            large_file_bytes: 2 * 1024 * 1024,
            large_page_bytes: 64 * 1024,
            chunk_bytes: 32 * 1024,
            file_budget_bytes: 1024 * 1024,
            prompt_budget_bytes: 4 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EditConfig {
    pub max_edits: usize,
    pub noop_loop_threshold: usize,
}

impl Default for EditConfig {
    fn default() -> Self {
        Self {
            max_edits: 32,
            noop_loop_threshold: 3,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WriteConfig {
    pub hash_echo_min_hits: usize,
}

impl Default for WriteConfig {
    fn default() -> Self {
        Self {
            hash_echo_min_hits: 2,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GrepConfig {
    pub max_files: usize,
    pub max_matches_per_file: usize,
    pub max_matches_total: usize,
    pub line_max_chars: usize,
    pub output_bytes: usize,
    pub context_before: usize,
    pub context_after: usize,
    pub max_file_bytes: u64,
    pub timeout_ms: u64,
    pub max_candidate_files: usize,
}

impl Default for GrepConfig {
    fn default() -> Self {
        Self {
            max_files: 20,
            max_matches_per_file: 20,
            max_matches_total: 200,
            line_max_chars: 200,
            output_bytes: 131_072,
            context_before: 0,
            context_after: 0,
            max_file_bytes: 4_194_304,
            timeout_ms: 30_000,
            max_candidate_files: 20_000,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FindConfig {
    pub limit: usize,
    pub timeout_ms: u64,
}

impl Default for FindConfig {
    fn default() -> Self {
        Self {
            limit: 200,
            timeout_ms: 5000,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TodoConfig {
    pub enabled: bool,
    /// 清单有未完成项且长时间未变更时提醒模型。
    pub reminders: bool,
    /// 首次提醒前的工具调用次数；清单变更后重新计数。
    pub reminders_after: u32,
    /// 后续提醒间隔逐次翻倍，达到此调用次数后保持不变。
    pub reminders_max_interval: u32,
}

impl Default for TodoConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            reminders: true,
            reminders_after: 20,
            reminders_max_interval: 80,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserProfileMode {
    #[default]
    Persistent,
    Ephemeral,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserToolConfig {
    pub enabled: bool,
    pub executable: String,
    pub cdp_url: String,
    pub headless: bool,
    pub profile_mode: BrowserProfileMode,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub idle_timeout_secs: u64,
    pub deny_domains: Vec<String>,
}

impl Default for BrowserToolConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            executable: "auto".into(),
            cdp_url: String::new(),
            headless: true,
            profile_mode: BrowserProfileMode::Persistent,
            viewport_width: 1280,
            viewport_height: 800,
            idle_timeout_secs: 300,
            deny_domains: Vec::new(),
        }
    }
}

impl BrowserToolConfig {
    /// 转换为 `moc-browser` 运行时配置，持久化 Profile 位于 `$MOC_HOME/browser-profile`。
    pub fn to_runtime_config(&self, home: &std::path::Path) -> moc_browser::BrowserConfig {
        moc_browser::BrowserConfig {
            enabled: self.enabled,
            executable: self.executable.clone(),
            cdp_url: self.cdp_url.clone(),
            headless: self.headless,
            profile_mode: match self.profile_mode {
                BrowserProfileMode::Persistent => moc_browser::ProfileMode::Persistent,
                BrowserProfileMode::Ephemeral => moc_browser::ProfileMode::Ephemeral,
            },
            profile_dir: home.join("browser-profile"),
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
            idle_timeout_secs: self.idle_timeout_secs,
            deny_domains: self.deny_domains.clone(),
        }
    }
}

fn validate_browser(config: &BrowserToolConfig) -> Result<(), crate::error::CoreError> {
    if config.executable.chars().any(char::is_control) {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_browser_executable_invalid").into_owned(),
        ));
    }
    let cdp = config.cdp_url.trim();
    if cdp.chars().any(char::is_control) {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_browser_cdp_url_invalid").into_owned(),
        ));
    }
    if !cdp.is_empty()
        && !(cdp.starts_with("http://")
            || cdp.starts_with("https://")
            || cdp.starts_with("ws://")
            || cdp.starts_with("wss://"))
    {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_browser_cdp_url_invalid").into_owned(),
        ));
    }
    if !(320..=3840).contains(&config.viewport_width)
        || !(240..=2160).contains(&config.viewport_height)
    {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_browser_viewport_invalid").into_owned(),
        ));
    }
    if !(10..=86_400).contains(&config.idle_timeout_secs) {
        return Err(crate::error::CoreError::Config(
            t!("core.err.tools_browser_idle_timeout_invalid").into_owned(),
        ));
    }
    Ok(())
}

/// `[tools.report]`：模型上报工具问题与改进建议的开关（默认关闭）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReportToolConfig {
    /// 是否向模型暴露 `report` 工具；开启后对所有模式、子代理与 PTC 可见，仅本地压缩留存。
    pub enabled: bool,
}
