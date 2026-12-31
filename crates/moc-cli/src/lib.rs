//! moc-cli：命令行入口。
//!
//! 行式与 ACP 前端日志写 stderr，避免污染 stdout；Web 前端落 `~/.moc/web.log`。

#![forbid(unsafe_code)]

pub mod args;
mod commands;
mod print;
mod render;
mod repl;
pub mod restart;
pub mod shared;
pub mod update;
pub fn is_shared(args: &CliArgs, frontend: Frontend) -> bool {
    std::env::var_os("MOC_SHARED_CORE").as_deref() == Some(std::ffi::OsStr::new("1"))
        && !args.models
        && (frontend == Frontend::Web || (frontend == Frontend::Default && repl::use_tui(args)))
}

pub use args::CliArgs;
pub use args::OutputFormat;

/// 所有前端与自更新共用的产品版本；发布构建由校验过的 Git tag 注入。
/// 仅在最终二进制 crate 读取 `option_env!`，确保新 tag 只重编 `moc-cli` 而不波及上游库。
pub const VERSION: &str = match option_env!("MOC_RELEASE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// 以退出码标识的 `--print` 失败类别（权限拒绝 / 超出轮次等）：
/// 它穿过 anyhow 错误链，main 里 downcast 后按 `code` 退出进程。
/// 一般性错误仍是普通 anyhow 错误，退出码为 1。
#[derive(Debug)]
pub struct CliExit {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for CliExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliExit {}

/// 前端形态：`moc`（默认 TUI / REPL / print）、`moc web`、`moc acp`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frontend {
    Default,
    Web,
    Acp,
}

pub async fn run(config: CliArgs, frontend: Frontend) -> anyhow::Result<Option<restart::Restart>> {
    // 进程级资源采样（`/monitor` 的数据源）：所有前端形态共用同一个环形缓冲，
    // worker 子进程走独立入口不经过这里。
    moc_core::procstats::start();
    // TUI 有 moc-tui 自己的文件日志；Web 后台日志落 `~/.moc/web.log` 避免刷屏终端；
    // 行式前端（REPL / print / --list / ACP）保留 stderr 订阅者，否则内核告警会丢失。
    let web_log_path = if frontend == Frontend::Web {
        init_web_logging()
    } else {
        if frontend != Frontend::Default || !repl::use_tui(&config) {
            init_logging();
        }
        None
    };
    repl::run(config, frontend, web_log_path).await
}

/// 给 `moc web` 装文件日志订阅者，避免后台运行时日志刷屏占用终端。
///
/// 路径与 `moc-tui` 的 `tui.log` 对齐（`$MOC_HOME/web.log` 或 `~/.moc/web.log`）；
/// 默认级别 `info`，可用 `RUST_LOG` / `MOC_LOG` 调整。打开文件失败时退回 stderr，
/// 保证告警与错误不丢失。
fn init_web_logging() -> Option<std::path::PathBuf> {
    let path = web_log_path();
    let Ok(log) = moc_core::logging::RollingLog::open(&path) else {
        init_logging();
        return None;
    };
    let _ = tracing_subscriber::fmt()
        .with_writer(move || log.clone())
        .with_ansi(false)
        .with_target(true)
        .with_max_level(log_level())
        .try_init();
    Some(path)
}

fn web_log_path() -> std::path::PathBuf {
    let dir = std::env::var_os("MOC_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|value| !value.is_empty())
                .map(|home| std::path::PathBuf::from(home).join(".moc"))
        })
        .unwrap_or_else(std::env::temp_dir);
    dir.join("web.log")
}

/// 为行式前端安装 stderr 订阅者；若已被其它前端初始化则保持现状。
///
/// 格式与 moc-tui 的文件日志一致（默认 fmt、带 target），但写 stderr 且默认 `info`：
/// 面向交互终端，DEBUG 会把会话输出淹掉，需要排查时用 `RUST_LOG` / `MOC_LOG` 提级。
fn init_logging() {
    use std::io::IsTerminal as _;

    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_target(true)
        .with_max_level(log_level())
        .try_init();
}

/// 生效的日志级别：`RUST_LOG` / `MOC_LOG` 取首个可解析的值，默认 `info`。
fn log_level() -> tracing::Level {
    ["RUST_LOG", "MOC_LOG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find_map(|value| parse_level(&value))
        .unwrap_or(tracing::Level::INFO)
}

/// 解析级别名；无法识别（含空值、`off`）视为未设置。
fn parse_level(value: &str) -> Option<tracing::Level> {
    match value.trim().to_ascii_lowercase().as_str() {
        "trace" => Some(tracing::Level::TRACE),
        "debug" => Some(tracing::Level::DEBUG),
        "info" => Some(tracing::Level::INFO),
        "warn" | "warning" => Some(tracing::Level::WARN),
        "error" => Some(tracing::Level::ERROR),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 级别解析：认识的名字都认，未知值退回「未设置」（由调用方给默认值）。
    #[test]
    fn parses_log_level_names() {
        assert_eq!(parse_level("DEBUG"), Some(tracing::Level::DEBUG));
        assert_eq!(parse_level(" warn "), Some(tracing::Level::WARN));
        assert_eq!(parse_level("Trace"), Some(tracing::Level::TRACE));
        assert_eq!(parse_level("warning"), Some(tracing::Level::WARN));
        assert_eq!(parse_level("error"), Some(tracing::Level::ERROR));
        assert_eq!(parse_level(""), None);
        assert_eq!(parse_level("moc=debug"), None);
    }

    #[test]
    fn web_logging_writer_rotates_while_subscriber_is_running() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.log");
        let log = moc_core::logging::RollingLog::open(&path).unwrap();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || log.clone())
            .with_ansi(false)
            .without_time()
            .finish();
        // 先填满当前文件，真实 tracing 事件应触发运行期滚动。
        std::fs::write(&path, vec![b'x'; 8 * 1024 * 1024]).unwrap();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("日志滚动后继续记录");
        });
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("日志滚动后继续记录")
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("web.log.1"))
                .unwrap()
                .len(),
            8 * 1024 * 1024
        );
    }
}
