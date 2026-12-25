//! 前端（TUI / Web / ACP）与 `moc-core` 之间的类型擦除宿主契约。
//!
//! 三个前端仅依赖本模块 trait 与 [`CoreServerHandle`]，不再直接依赖 `moc-core`，
//! 从而在编译期与 `moc-core` 完全解耦并并行构建。

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use moc_protocol::{ServerConnection, ServerOptions};

use crate::error::CoreError;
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
    fn server(&self, options: ServerOptions) -> CoreServerHandle;
}

/// Web Image Playground 所需的最小已解析生图模型投影。
#[derive(Debug, Clone)]
pub struct WebImageModel {
    pub id: String,
    pub provider_id: String,
    pub model_id: String,
    pub protocol: moc_llm::Protocol,
}

/// 捕获解析时的配置快照，输入准备完毕后才申请并发许可。
pub type WebImageRequest = Box<
    dyn for<'a> FnOnce(
            &'a str,
            &'a [moc_llm::ImageInputFile],
            &'a moc_llm::ImageGenParams,
        )
            -> BoxFuture<'a, Result<moc_llm::ImageGenResponse, moc_llm::ImageGenError>>
        + Send,
>;

/// Web 前端依赖的核心宿主契约。
pub trait WebHost: Send + Sync + 'static {
    fn config_home(&self) -> PathBuf;
    fn features(&self) -> moc_protocol::features::FeatureStates;
    fn sandbox_support(&self) -> SandboxSupport;
    fn browser_manager(&self) -> Arc<moc_browser::BrowserManager>;
    fn server(&self, options: ServerOptions) -> CoreServerHandle;
    fn session_uploads_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<PathBuf, CoreError>>;
    fn session_browser_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<PathBuf, CoreError>>;
    fn stop_browser_agent<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<usize, CoreError>>;
    fn root_session_id<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, String>;
    fn session_browser_config<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, moc_browser::BrowserConfig>;
    fn available_image_models(&self) -> Vec<WebImageModel>;
    fn prepare_image_request(
        &self,
        selector: &str,
    ) -> Result<(moc_llm::Protocol, WebImageRequest), String>;
    fn read_report_month(&self, month: Option<&str>) -> std::io::Result<serde_json::Value>;
    fn swarm_screenshot_path<'a>(
        &'a self,
        session_id: &'a str,
        swarm_id: &'a str,
        seq: u64,
    ) -> BoxFuture<'a, Result<PathBuf, CoreError>>;
}
