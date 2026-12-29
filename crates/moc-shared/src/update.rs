//! 前端共享的产品更新状态。选版、下载地址、程序路径和进程切换只由 CLI 持有。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Unavailable,
    Idle,
    Checking,
    Available,
    Downloading,
    Verifying,
    Installing,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseNote {
    pub tag: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub phase: Phase,
    pub current: &'static str,
    pub auto_check: bool,
    pub target: Option<String>,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub bytes_per_second: u64,
    pub error: Option<String>,
    /// 发布说明按需读取，避免进度推送反复携带大段文本。
    #[serde(skip)]
    pub notes: Arc<[ReleaseNote]>,
}

/// 同一进程的所有界面订阅同一个快照。安装只接受已经展示的目标版本。
pub trait UpdateService: Send + Sync {
    fn subscribe(&self) -> watch::Receiver<UpdateStatus>;
    fn check(&self) -> bool;
    fn install(&self, target: &str) -> bool;
    fn set_auto_check(&self, enabled: bool) -> std::io::Result<()>;
}
