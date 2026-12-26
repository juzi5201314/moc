//! 方言感知的命令语法扫描、POSIX/Windows/内联脚本安全护栏与持久化沙盒放行规则。
//!
//! 从 `moc-core` 独立后仅依赖 `moc-i18n` 与解析/正则底层库，不依赖 `moc-protocol`、
//! `moc-llm`、`moc-shared` 或异步运行时，可在工作区构建最早期完全脱离关键路径并行编译。

#[cfg(windows)]
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

pub mod guard;
pub mod rules;
pub mod sandbox_paths;
pub mod syntax;

/// 实际执行命令的 shell 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellKind {
    Bash,
    Zsh,
    Sh,
    Fish,
    Nushell,
    GitBash,
    PowerShell,
    Cmd,
}

impl ShellKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Sh => "sh",
            Self::Fish => "fish",
            Self::Nushell => "nu",
            Self::GitBash => "git-bash",
            Self::PowerShell => "powershell",
            Self::Cmd => "cmd",
        }
    }
}

/// 返回用户主目录，兼容 Unix、原生 Windows 和 Git Bash。
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(path) = std::env::var_os("USERPROFILE") {
            return Some(PathBuf::from(path));
        }
        if let (Some(drive), Some(path)) =
            (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
        {
            let mut home = OsString::from(drive);
            home.push(path);
            return Some(PathBuf::from(home));
        }
    }
    std::env::var_os("HOME").map(PathBuf::from)
}

/// 护栏规则校验失败（如自定义 `deny_patterns` 含非法正则）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardError(pub String);

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GuardError {}

/// 默认双向 `rm` 递归强制删除正则（与 `defaults.toml` 首两条规则逐字符一致）。
/// 供语义护栏仅对默认 `rm` 规则按已审查字节跨度去重，不压制用户自定义规则。
pub const DEFAULT_RM_DENY_PATTERNS: [&str; 2] = [
    r#"(?i)\brm\b[^;&|\n]*?(?:-[a-z]*(?:r[a-z]*f|f[a-z]*r)[a-z]*|(?:-[a-z]*r[a-z]*|--recursive)[^;&|\n]*?\s+(?:-[a-z]*f[a-z]*|--force)\b|(?:-[a-z]*f[a-z]*|--force)[^;&|\n]*?\s+(?:-[a-z]*r[a-z]*|--recursive)\b)[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)"#,
    r#"(?i)\brm\b[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)[^;&|\n]*?(?:-[a-z]*(?:r[a-z]*f|f[a-z]*r)[a-z]*|(?:-[a-z]*r[a-z]*|--recursive)[^;&|\n]*?\s+(?:-[a-z]*f[a-z]*|--force)\b|(?:-[a-z]*f[a-z]*|--force)[^;&|\n]*?\s+(?:-[a-z]*r[a-z]*|--recursive)\b)"#,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Filesystem,
    Command,
}

use Scope::{Command, Filesystem};

// 与 defaults.toml 的顺序一致，沙盒只使用独立于可写范围的命令规则。
const DEFAULT_RULES: &[(Scope, &str)] = &[
    // 递归删除作用于整个文件环境；rm 标志可前可后，支持长短选项混写。
    (Filesystem, DEFAULT_RM_DENY_PATTERNS[0]),
    (Filesystem, DEFAULT_RM_DENY_PATTERNS[1]),
    // find 对整个环境 -delete / -exec rm / 管道进 xargs rm。
    (
        Filesystem,
        r#"(?i)\bfind\b[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)[^;&|\n]*(?:-delete\b|-exec(?:dir)?[^;&|\n]*\brm\b)"#,
    ),
    (
        Filesystem,
        r#"(?i)\bfind\b[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)[^;&\n]*\|\s*xargs[^;&|\n]*\brm\b"#,
    ),
    // chmod/chown/chgrp 递归作用于整个环境。
    (
        Filesystem,
        r#"(?i)\b(?:chmod|chown|chgrp)\s+[^;&|\n]*-[a-z]*r[a-z]*\s[^;&|\n]*?(?:^|[\s;&|"'{(=,:])(?:/{1,2}(?:\.{0,2}|\*)?/?\*?|~[-\w]*/?\*?|\$\{?HOME\}?/?\*?|/(?:etc|usr|var|bin|sbin|lib(?:32|64)?|boot|root|home|opt|srv|sys|proc|dev|mnt|media|run)(?:/[-\w.]+)?/?\*?|/tmp/?\*?)(?:[\s;&|"'{)`]|$)"#,
    ),
    // fork 炸弹。
    (Command, r":\(\)\s*\{\s*:\|\s*:\s*&\s*\};:"),
    // 格式化或覆写块设备与分区表。
    (
        Command,
        r#"(?i)\b(?:mkfs(?:\.[\w-]+)?|mke2fs|mkdosfs|mkntfs|mkexfatfs|mkudffs|mkhfs|mkswap)\b"#,
    ),
    (
        Command,
        r"(?i)\bdd\s+.*of=/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)",
    ),
    (
        Command,
        r"(?i)(?:>\s*|\btee\b[^;&|\n]*?)/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)",
    ),
    (
        Command,
        r"(?i)\b(?:cp|mv|install|rsync)\s+\S+\s+[^;&|\n]*/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)",
    ),
    (
        Command,
        r"(?i)\btar\s+[^;&|\n]*-[a-z]*c[a-z]*f[a-z]*\s*/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)",
    ),
    (
        Command,
        r"(?i)\bshred\b[^;&|\n]*/dev/(?:sd|hd|vd|xvd|nvme|mmcblk|loop|dm-|disk)",
    ),
    (Command, r"(?i)\bwipefs\b[^;&|\n]*(?:-a\b|--all\b)"),
    (
        Command,
        r"(?i)\b(?:fdisk|sfdisk)\s+/dev/|\bparted\s+(?:-\S+\s+)*/dev/\S+\s+(?:mklabel|mkpart|rm|move|resize|rescue|set)\b|\bsgdisk\b[^;&|\n]*(?:-Z\b|--zap-all\b)",
    ),
    // 覆写关键系统账户/引导文件。
    (
        Filesystem,
        r"(?i)(?:>\s*|\btee\b[^;&|\n]*?)/etc/(?:passwd|shadow|sudoers|gshadow|fstab)\b",
    ),
    // 命令位置的关机/磁盘破坏动词；分隔符锚定避免误伤 clang-format 等命令名。
    (
        Command,
        r#"(?i)(?:^|[;&|`'"({\n])\s*(?:(?:sudo|doas|pkexec|run0|busybox)\s+)?(?:shutdown|reboot|halt|poweroff|diskpart|stop-computer|restart-computer|clear-disk|initialize-disk|remove-partition|format-volume)\b"#,
    ),
    // Windows 磁盘格式化命令 format（要求同行后跟盘符、/开关或 UNC 卷路径，避免误伤 JS/JSON 字段）。
    (
        Command,
        r#"(?i)(?:^|[;&|`'"({\n])[ \t]*(?:(?:sudo|doas|pkexec|run0|busybox)[ \t]+)?format(?:\.(?:com|exe))?[ \t]+['"]?(?:[a-z]:|/[a-z]|\\\\)"#,
    ),
    (
        Command,
        r"(?i)\bsystemctl\s+[^;&|\n]*\b(?:halt|poweroff|reboot|kexec|soft-reboot)\b",
    ),
    // 销毁存储卷、系统账户、防火墙规则、swap、cron。
    (
        Command,
        r"(?i)\b(?:lvremove|vgremove|pvremove|userdel|groupdel|deluser|delgroup)\b|\bcryptsetup\s+(?:luksFormat|luksErase|erase|reencrypt)\b|\bzpool\s+(?:destroy|labelclear)\b|\bzfs\s+destroy\b[^;&|\n]*-[a-z]*r[a-z]*",
    ),
    (
        Command,
        r"(?i)\bip6?tables\b[^;&|\n]*-F\b|\bnft\s+flush\b|\bswapoff\s+[^;&|\n]*-a\b|\bcrontab\s+-[a-z]*r",
    ),
    // 向全部进程发信号。
    (
        Command,
        r#"\b(?:kill|skill)\b[^;&|\n]*\s-1\s*(?:[;&|]|$)|\bpkill\s+[^;&|\n]*-f\s*['"]?\.['"]?\s*(?:[;&|]|$)"#,
    ),
];

/// `[tools.bash].deny_patterns` 的默认规则集合。
pub fn default_deny_patterns() -> Vec<String> {
    DEFAULT_RULES
        .iter()
        .map(|&(_, rule)| rule.to_owned())
        .collect()
}

fn sandbox_deny_patterns() -> &'static [String] {
    static RULES: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        DEFAULT_RULES
            .iter()
            .filter(|(scope, _)| *scope == Command)
            .map(|&(_, rule)| rule.to_owned())
            .collect()
    });
    &RULES
}
