//! bash 子进程的资源上限：Linux 走 cgroup v2（经 systemd user manager），Windows 走 Job Object。
//!
//! 参数全部来自 `[tools.bash.limits]`；0 表示该项不限。Linux 的 `memory.high` 依赖宿主
//! swap 才能把匿名页换出并继续推进，无 swap 时自动跳过，避免进程无限期停等。

use moc_i18n::t;
use std::ffi::OsString;
use std::sync::LazyLock;

use serde::Deserialize;
use uuid::Uuid;

#[cfg(target_os = "linux")]
pub(crate) mod shared;
const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

/// 配置形状；与 `[tools.bash.limits]` 一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BashLimitsConfig {
    pub enabled: bool,
    /// CPU 核数上限；0 表示不限。
    pub cpu_cores: u32,
    /// 内存软限（字节）：超过就节流；0 表示不节流。仅 Linux 生效。
    pub memory_high_bytes: u64,
    /// 内存硬顶（字节）：超限触发 OOM 终止；0 表示不设。仅 Linux 生效。
    pub memory_max_bytes: u64,
    /// 本进程所有受限命令共用的内存硬顶（字节）；0 表示不设。仅 Linux 生效。
    pub memory_total_bytes: u64,
    /// swap 预算（字节）；0 表示不限制。仅 Linux 生效。
    pub memory_swap_bytes: u64,
}

impl Default for BashLimitsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            cpu_cores: 4,
            memory_high_bytes: 8 * GIB,
            memory_max_bytes: 12 * GIB,
            memory_total_bytes: 0,
            memory_swap_bytes: 4 * GIB,
        }
    }
}

impl BashLimitsConfig {
    /// 关闭时返回 `None`，调用方据此完全跳过探测与包装。
    pub fn resolve(&self) -> Option<BashLimits> {
        self.enabled.then_some(BashLimits {
            cpu_cores: self.cpu_cores,
            memory_high_bytes: self.memory_high_bytes,
            memory_max_bytes: self.memory_max_bytes,
            memory_total_bytes: self.memory_total_bytes,
            memory_swap_bytes: self.memory_swap_bytes,
        })
    }

    /// 只在启用时校验；返回的错误已带完整字段路径。
    pub fn validate(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        if self.cpu_cores == 0
            && self.memory_high_bytes == 0
            && self.memory_max_bytes == 0
            && self.memory_total_bytes == 0
            && self.memory_swap_bytes == 0
        {
            return Err(t!("core.err.bash_limits_empty").into_owned());
        }
        if self.cpu_cores > 256 {
            return Err(t!("core.err.bash_limits_cpu").into_owned());
        }
        for (field, value) in [
            ("memory_high_bytes", self.memory_high_bytes),
            ("memory_max_bytes", self.memory_max_bytes),
            ("memory_total_bytes", self.memory_total_bytes),
        ] {
            if value != 0 && value < 64 * MIB {
                return Err(t!("core.err.limits_min", field = field).into_owned());
            }
        }
        if self.memory_high_bytes != 0
            && self.memory_max_bytes != 0
            && self.memory_high_bytes > self.memory_max_bytes
        {
            return Err(t!("core.err.bash_limits_mem_order").into_owned());
        }
        Ok(())
    }
}

/// 已解析的资源上限；0 表示该项不限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    windows,
    derive(serde::Serialize, Deserialize),
    serde(deny_unknown_fields)
)]
pub struct BashLimits {
    pub cpu_cores: u32,
    pub memory_high_bytes: u64,
    pub memory_max_bytes: u64,
    #[cfg_attr(windows, serde(skip))]
    pub memory_total_bytes: u64,
    pub memory_swap_bytes: u64,
}

impl BashLimits {
    /// 按平台能力裁剪：Windows 不做内存限制；Linux 无 swap 时跳过软限。
    pub fn effective(self) -> Self {
        trim(self, support())
    }

    pub(crate) fn has_memory_cap(self) -> bool {
        cfg!(target_os = "linux")
            && (self.memory_max_bytes != 0 || self.memory_total_bytes != 0)
            && support().available
    }
}

/// 平台能力；进程内只探测一次。
#[derive(Debug, Clone, Copy)]
pub struct Support {
    /// 当前平台能否施加限制。
    pub available: bool,
    /// 宿主是否有 swap；只有 Linux 的 `memory.high` 依赖它。
    pub swap: bool,
}

pub fn support() -> Support {
    static SUPPORT: LazyLock<Support> = LazyLock::new(detect);
    *SUPPORT
}

/// 未启用时原样返回。Linux 显式要求共享预算时，不能静默放行未受限命令。
pub(crate) fn wrap(
    program: OsString,
    args: Vec<OsString>,
    limits: Option<BashLimits>,
) -> std::io::Result<(OsString, Vec<OsString>)> {
    let Some(limits) = limits else {
        return Ok((program, args));
    };
    if !support().available {
        if cfg!(target_os = "linux") && limits.memory_total_bytes != 0 {
            return Err(std::io::Error::other(
                "Shared Bash memory budget requires a working systemd user manager; command not run.",
            ));
        }
        return Ok((program, args));
    }
    #[cfg(target_os = "linux")]
    {
        let runner = runner().expect("资源限制探测已成功");
        let mut wrapped: Vec<OsString> = vec![
            "--user".into(),
            "--scope".into(),
            "--quiet".into(),
            "--collect".into(),
            "--unit".into(),
            short_unit_id().into(),
        ];
        if limits.memory_total_bytes != 0 {
            wrapped.push(shared::slice_arg(limits.memory_total_bytes)?);
        }
        if runner.expand_environment_option {
            wrapped.push("--expand-environment=no".into());
        }
        wrapped.extend(properties(&limits.effective()));
        wrapped.push("--".into());
        wrapped.push(program);
        wrapped.extend(args);
        Ok((runner.program.as_os_str().to_owned(), wrapped))
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Windows 的 CPU 限速挂在 Job Object 上，不改命令行。
        let _ = limits;
        Ok((program, args))
    }
}

/// `<env>` 里的那一行；调用方保证 `enabled=true`。
pub fn prompt_line(config: &BashLimitsConfig) -> Option<String> {
    let limits = config.resolve()?;
    support()
        .available
        .then(|| format!("bash limits: {}", describe(&limits)))
}

/// 模型可见的一句话事实说明，例如 `4 cores, memory high 8.0 GiB / max 12.0 GiB (cgroup v2)`。
pub fn describe(limits: &BashLimits) -> String {
    render(&limits.effective())
}

/// scope 创建失败的 stderr 签名；只用于给模型追加提示，不改变退出码。
pub(crate) fn failure_in(text: &str) -> bool {
    text.contains("Failed to start transient scope unit")
}

/// Windows Job Object 的 `CpuRate`（1/100 百分比）；`None` 表示不需要设置。
///
/// 纯计算，便于在任意平台测试；实际设置见 `tools/bash/group.rs`。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_cpu_rate(limits: BashLimits, total_cores: usize) -> Option<u32> {
    let cores = usize::try_from(limits.cpu_cores).ok()?;
    if cores == 0 || total_cores == 0 || cores >= total_cores {
        return None;
    }
    let rate = cores.saturating_mul(10_000) / total_cores;
    u32::try_from(rate.clamp(1, 10_000)).ok()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn properties(limits: &BashLimits) -> Vec<OsString> {
    let mut properties = Vec::new();
    if limits.cpu_cores > 0 {
        properties.push("-p".into());
        properties.push(format!("CPUQuota={}%", u64::from(limits.cpu_cores) * 100).into());
    }
    for (name, value) in [
        ("MemoryHigh", limits.memory_high_bytes),
        ("MemoryMax", limits.memory_max_bytes),
        ("MemorySwapMax", limits.memory_swap_bytes),
    ] {
        if value > 0 {
            properties.push("-p".into());
            properties.push(format!("{name}={value}").into());
        }
    }
    properties
}

fn trim(limits: BashLimits, support: Support) -> BashLimits {
    let mut limits = limits;
    if cfg!(windows) {
        limits.memory_high_bytes = 0;
        limits.memory_max_bytes = 0;
        limits.memory_total_bytes = 0;
        limits.memory_swap_bytes = 0;
    } else if !support.swap {
        limits.memory_high_bytes = 0;
    }
    limits
}

fn render(limits: &BashLimits) -> String {
    let mut parts = Vec::new();
    if limits.cpu_cores > 0 {
        parts.push(format!("{} cores", limits.cpu_cores));
    }
    if limits.memory_max_bytes > 0 {
        if limits.memory_high_bytes > 0 {
            parts.push(format!(
                "memory high {} / max {}",
                gib(limits.memory_high_bytes),
                gib(limits.memory_max_bytes)
            ));
        } else {
            parts.push(format!("memory max {}", gib(limits.memory_max_bytes)));
        }
    }
    if limits.memory_total_bytes > 0 {
        parts.push(format!(
            "shared memory cap {}",
            gib(limits.memory_total_bytes)
        ));
    }
    if limits.memory_swap_bytes > 0 {
        parts.push(format!("swap max {}", gib(limits.memory_swap_bytes)));
    }
    let mechanism = if cfg!(windows) {
        "Windows Job Object"
    } else {
        "cgroup v2"
    };
    format!("{} ({mechanism})", parts.join(", "))
}

fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn short_unit_id() -> String {
    // UUIDv7 的前 12 个十六进制字符是毫秒时间戳，同一毫秒内会重复，必须用完整随机尾部。
    format!("moc-bash-{}", Uuid::now_v7().simple())
}

#[cfg(target_os = "linux")]
fn detect() -> Support {
    let swap = swap_present();
    let available = runner().is_some();
    if !available {
        tracing::warn!(
            "bash 资源限制不可用：systemd user manager 探测失败，启用共享预算的命令将被拒绝，其余命令不受限"
        );
    }
    Support { available, swap }
}

#[cfg(windows)]
fn detect() -> Support {
    Support {
        available: true,
        swap: false,
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn detect() -> Support {
    tracing::warn!("bash 资源限制不可用：当前平台没有可用的限流后端");
    Support {
        available: false,
        swap: false,
    }
}

#[cfg(target_os = "linux")]
struct Runner {
    program: std::path::PathBuf,
    expand_environment_option: bool,
}

#[cfg(target_os = "linux")]
fn runner() -> Option<&'static Runner> {
    static RUNNER: LazyLock<Option<Runner>> = LazyLock::new(|| {
        // 探测与执行绑定宿主 PATH 中同一个绝对路径，不再由工具 env.PATH 选启动器。
        let program = crate::sandbox::linux::host_program("systemd-run")?;
        let mut command = crate::shell::ChildKind::Shell.command(&program);
        command.arg("--version");
        let version = crate::sandbox::linux::probe_program(command).ok()?;
        let version = std::str::from_utf8(&version)
            .ok()?
            .split_whitespace()
            .nth(1)?
            .parse::<u32>()
            .ok()?;
        // 254 起支持此选项；更早的 scope 本来就不展开环境变量。
        let runner = Runner {
            program,
            expand_environment_option: version >= 254,
        };
        probe(&runner).then_some(runner)
    });
    RUNNER.as_ref()
}

#[cfg(target_os = "linux")]
fn probe(runner: &Runner) -> bool {
    let mut command = crate::shell::ChildKind::Shell.command(&runner.program);
    command.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "-p",
        "CPUQuota=100%",
        "-p",
        "MemoryMax=67108864",
    ]);
    if runner.expand_environment_option {
        command.arg("--expand-environment=no");
    }
    command.args(["--", "/bin/true"]);
    crate::sandbox::linux::probe_program(command).is_ok()
}

#[cfg(target_os = "linux")]
fn swap_present() -> bool {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("SwapTotal:"))
                .and_then(|rest| rest.trim().strip_suffix("kB"))
                .and_then(|value| value.trim().parse::<u64>().ok())
        })
        .is_some_and(|kib| kib > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> BashLimits {
        BashLimits {
            cpu_cores: 4,
            memory_high_bytes: 8 * GIB,
            memory_max_bytes: 12 * GIB,
            memory_total_bytes: 0,
            memory_swap_bytes: 4 * GIB,
        }
    }

    fn text(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn properties_follow_the_configured_values() {
        assert_eq!(
            text(properties(&limits())),
            vec![
                "-p",
                "CPUQuota=400%",
                "-p",
                "MemoryHigh=8589934592",
                "-p",
                "MemoryMax=12884901888",
                "-p",
                "MemorySwapMax=4294967296",
            ]
        );
        let only_cpu = BashLimits {
            cpu_cores: 2,
            memory_high_bytes: 0,
            memory_max_bytes: 0,
            memory_total_bytes: 0,
            memory_swap_bytes: 0,
        };
        assert_eq!(text(properties(&only_cpu)), vec!["-p", "CPUQuota=200%"]);
        let none = BashLimits {
            cpu_cores: 0,
            ..only_cpu
        };
        assert!(properties(&none).is_empty());
    }

    #[test]
    fn trim_skips_memory_high_without_swap() {
        let trimmed = trim(
            limits(),
            Support {
                available: true,
                swap: false,
            },
        );
        assert_eq!(trimmed.memory_high_bytes, 0);
        assert_eq!(trimmed.memory_max_bytes, 12 * GIB);
        if !cfg!(windows) {
            let kept = trim(
                limits(),
                Support {
                    available: true,
                    swap: true,
                },
            );
            assert_eq!(kept.memory_high_bytes, 8 * GIB);
        }
    }

    #[test]
    fn validation_names_the_field_and_rejects_empty_or_inverted_limits() {
        moc_i18n::set_locale("zh");
        let mut config = BashLimitsConfig {
            enabled: true,
            ..Default::default()
        };
        assert!(config.validate().is_ok());

        config.cpu_cores = 0;
        config.memory_high_bytes = 0;
        config.memory_max_bytes = 0;
        config.memory_swap_bytes = 0;
        assert!(
            config
                .validate()
                .unwrap_err()
                .contains("至少要配置一项限制")
        );

        config.memory_total_bytes = 64 * MIB;
        assert!(config.validate().is_ok());
        let shared = config.resolve().unwrap();
        assert_eq!(shared.memory_total_bytes, 64 * MIB);
        assert!(properties(&shared).is_empty(), "总预算不能变成单命令限额");
        assert!(render(&shared).contains("shared"));
        config.memory_total_bytes -= 1;
        assert!(
            config
                .validate()
                .unwrap_err()
                .contains("memory_total_bytes")
        );
        config.memory_total_bytes = 0;
        config.memory_max_bytes = 12 * GIB;
        config.memory_high_bytes = 16 * GIB;
        assert!(
            config
                .validate()
                .unwrap_err()
                .contains("不得超过 memory_max_bytes")
        );

        config.memory_high_bytes = 16 * MIB;
        assert!(config.validate().unwrap_err().contains("至少 64 MiB"));

        config.memory_high_bytes = 8 * GIB;
        config.cpu_cores = 257;
        assert!(config.validate().unwrap_err().contains("不得超过 256"));

        config.cpu_cores = 4;
        config.enabled = false;
        config.memory_high_bytes = 1;
        assert!(config.validate().is_ok(), "关闭时不做限制性校验");
    }

    #[test]
    fn windows_cpu_rate_is_a_hundredth_of_a_percent_of_total_cores() {
        let limits = limits();
        assert_eq!(windows_cpu_rate(limits, 12), Some(3333));
        assert_eq!(windows_cpu_rate(limits, 4), None, "核数不少于总数时不限制");
        assert_eq!(windows_cpu_rate(limits, 0), None);
        let mut unlimited = limits;
        unlimited.cpu_cores = 0;
        assert_eq!(windows_cpu_rate(unlimited, 12), None);
        let mut one = limits;
        one.cpu_cores = 1;
        assert_eq!(windows_cpu_rate(one, 12), Some(833));
    }

    #[test]
    fn unit_ids_are_unique_per_command() {
        let first = short_unit_id();
        let second = short_unit_id();
        assert_ne!(first, second);
        assert!(first.starts_with("moc-bash-"));
        assert!(first.len() <= 64);
    }
}
