//! 全局产品版本号存储。
//!
//! 仅由最终二进制 `moc-cli` 在入口处通过 `option_env!("MOC_RELEASE_VERSION")` 注入，
//! 避免新发布 tag 触发 `moc-core` 及全部前端库级联重编。

use std::sync::OnceLock;

static VERSION: OnceLock<&'static str> = OnceLock::new();

/// 在进程启动时注入产品版本；多次调用保留首次值。
pub fn set_version(version: &'static str) {
    let _ = VERSION.set(version);
}

/// 返回当前进程的产品版本号；未显式注入时回退到工作区包版本。
pub fn version() -> &'static str {
    VERSION.get().copied().unwrap_or(env!("CARGO_PKG_VERSION"))
}
