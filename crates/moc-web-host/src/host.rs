//! Web 前端依赖的核心宿主契约与生图接口投影。

use std::path::PathBuf;
use std::sync::Arc;

use moc_protocol::ServerOptions;
use moc_shared::host::{BoxFuture, CoreServerHandle};
use moc_shared::sandbox::SandboxSupport;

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

/// 只能在当前宿主中消费一次；等待请求体期间不持有会话。
pub type FileAccess = Box<dyn Send + Sync>;
pub type UploadTicket = Box<dyn FnOnce() -> BoxFuture<'static, Result<FileAccess, String>> + Send>;
/// Web 前端依赖的核心宿主契约。
pub trait WebHost: Send + Sync + 'static {
    fn config_home(&self) -> PathBuf;
    fn terminal_proxy(&self) -> moc_network::Route;
    fn features(&self) -> moc_protocol::features::FeatureStates;
    fn sandbox_support(&self) -> SandboxSupport;
    fn browser_manager(&self) -> Arc<moc_browser::BrowserManager>;
    fn server(&self, options: ServerOptions) -> CoreServerHandle;
    /// 查询所有会话的（活动操作、运行中作业）数量。传入已确认的作业数时，
    /// 若空闲且没有新增作业，在同一次判定内封住后续操作准入。
    fn restart_activity(&self, confirmed_jobs: Option<usize>) -> BoxFuture<'_, (usize, usize)>;
    fn read_access<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<FileAccess, String>>;
    fn session_uploads_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<PathBuf, String>>;
    fn upload_ticket<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<UploadTicket, String>>;
    fn session_browser_dir<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<PathBuf, String>>;
    fn stop_browser_agent<'a>(
        &'a self,
        session_id: &'a str,
    ) -> BoxFuture<'a, Result<usize, String>>;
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
    ) -> BoxFuture<'a, Result<PathBuf, String>>;
    /// 计算受管/链接工作树应注入到 WebUI 终端 PTY 的环境变量（如 `CARGO_TARGET_DIR` 与 `[worktree.env]`）。
    fn worktree_env(&self, _cwd: &std::path::Path) -> Vec<(String, String)> {
        Vec::new()
    }
}
