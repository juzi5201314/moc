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

/// `[tools.bash].deny_patterns` 的默认规则集合。
pub fn default_deny_patterns() -> Vec<String> {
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
