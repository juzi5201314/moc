//! TUI 与 ACP 的宿主契约，以及三个前端共用的内嵌服务端句柄 [`CoreServerHandle`]。
//! Web 宿主契约在 `moc-web-host` 中，避免其他前端因浏览器和生图接口引入额外依赖。

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use moc_protocol::{ServerConnection, ServerOptions};

use crate::sandbox::SandboxSupport;

/// 宿主异步方法的统一装箱 Future 别名。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 内嵌协议服务端的类型擦除操作表。
pub trait CoreServerOps: Send + Sync {
    /// 建立一条独立内嵌 duplex 连接；具体传输与分发器实例化保留在 `moc-core`。
    fn connect(&self, capacity: usize) -> (tokio::io::DuplexStream, ServerConnection);

    /// 取消本服务端的全部活动连接。
    fn shutdown(&self);
}

/// 可克隆的内嵌服务端句柄。
#[derive(Clone)]
pub struct CoreServerHandle {
    inner: Arc<dyn CoreServerOps>,
}

impl CoreServerHandle {
    pub fn new(inner: Arc<dyn CoreServerOps>) -> Self {
        Self { inner }
    }

    pub fn connect(&self, capacity: usize) -> (tokio::io::DuplexStream, ServerConnection) {
        self.inner.connect(capacity)
    }

    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

/// ACP 前端依赖的核心宿主契约。
pub trait AcpHost: Send + Sync + 'static {
    fn server(&self, options: ServerOptions) -> CoreServerHandle;
}

/// TUI 前端依赖的核心宿主契约。
pub trait TuiHost: Send + Sync + 'static {
    fn config_home(&self) -> PathBuf;
    fn sandbox_support(&self) -> SandboxSupport;
    fn probe_browser(&self) -> moc_protocol::methods::BrowserProbeResult;
    /// 只在本机内嵌宿主提供。前端关闭发送端即交还借用页。
    fn personal_browser(
        &self,
        _session: String,
        _input: tokio::sync::mpsc::Receiver<serde_json::Value>,
        _output: tokio::sync::mpsc::Sender<serde_json::Value>,
    ) -> bool {
        false
    }
    fn server(&self, options: ServerOptions) -> CoreServerHandle;
}
