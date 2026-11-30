//! 协议桥：内嵌 core 的 JSON-RPC 连接与 UI 事件流。
//!
//! 连接样板与 moc-cli REPL 共用 `CoreServer` + `ClientBuilder`，区别只在：
//! 通知处理器不做渲染，只把事件转投 UI 队列；
//! 反向请求（授权 / 提问）通过 oneshot 把答复权交给主循环。

use std::sync::Arc;

use anyhow::Context;
use moc_core::Core;
use moc_i18n::t;
use moc_protocol::{
    ClientBuilder, ClientHandle, ClientInfo, ClientRequestContext, RpcError, RpcErrorCode,
    ServerConnection, ServerOptions,
    methods::{
        AskParams, AskResult, ClientCapabilities, ContextUsageResult, PermissionRequestParams,
        PermissionResult, SessionRequestAsk, SessionRequestPermission, SessionUpdateMethod,
        SessionUpdateParams,
    },
};
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender, channel};
use tokio_util::sync::CancellationToken;

/// 主流与旁路共用有界背压队列，不把旁路混入 SessionUpdate。
///
/// 两路共用容量 256 的有界队列；`SessionUpdateParams` 是热路径上的逐 delta 消息，
/// 装箱会让每次增量多一次分配，因此按值存放。队列上界固定，整体内存有界。
#[allow(clippy::large_enum_variant)]
pub enum UiUpdate {
    Session(SessionUpdateParams),
    Btw(moc_protocol::BtwUpdateParams),
}

/// UI 事件队列承载的消息。
pub enum AppEvent {
    /// 长消息后台布局完成，唤醒下一帧读取其结果。
    LayoutReady,
    SkillsCompacted(anyhow::Result<moc_protocol::SkillsCompactResult>),
    SkillsProgress(moc_protocol::SkillsProgressParams),
    BtwReturned {
        session_id: String,
        request_id: u64,
        result: anyhow::Result<moc_protocol::BtwResult>,
    },
    /// 成功卸载后才清掉该会话的旁路内存。
    SessionClosed {
        session_id: String,
    },
    SettingsResponse {
        panel: u64,
        /// 该回执对应的请求类型。
        job: crate::settings::Job,
        result: anyhow::Result<moc_protocol::ConfigReply>,
    },
    /// `/config` 中校验自定义或所选浏览器可执行路径的回执。
    BrowserTested {
        panel: u64,
        path: Vec<String>,
        label: String,
        executable: String,
        from_custom: bool,
        result: anyhow::Result<moc_protocol::BrowserTestResult>,
    },
    ConfigurationLoaded(moc_protocol::ConfigGetResult),
    PromptReturned {
        session: String,
        result: anyhow::Result<()>,
    },
    SteerReturned {
        session: String,
        /// 本地待发送项 ID（不是 core 分配的消息 ID）。
        prompt_id: u64,
        result: anyhow::Result<moc_protocol::SteerResult>,
    },
    UnsteerReturned {
        session: String,
        /// 本地待发送项 ID。
        prompt_id: u64,
        action: crate::queue::WithdrawAction,
        result: anyhow::Result<bool>,
    },
    PlanApproval(anyhow::Result<moc_protocol::methods::SessionPlanApproveResult>),
    /// 批注已落库；`prompt` 是 core 生成、由前端按普通提示发送的修订消息。
    PlanRevised(anyhow::Result<moc_protocol::methods::SessionPlanReviseResult>),
    /// 计划版本 diff 回执。
    PlanDiff(anyhow::Result<moc_protocol::methods::SessionPlanDiffResult>),
    /// 从权威会话状态重新载入待审计划。
    PlanReview(anyhow::Result<moc_protocol::methods::PlanInfo>),
    /// 新执行会话加载完成后，前端才能发起执行提示。
    PlanExecutionLoaded {
        result: anyhow::Result<moc_protocol::SessionLoadResult>,
        auto_prompt: Option<String>,
        source_session_id: Option<String>,
    },
    /// 授权请求；主循环收到后弹出模态，回选经 `reply` 送回协议层。
    Permission {
        params: PermissionRequestParams,
        reply: tokio::sync::oneshot::Sender<Result<PermissionResult, RpcError>>,
    },
    /// `ask` 工具的用户提问。
    Ask {
        params: AskParams,
        reply: tokio::sync::oneshot::Sender<Result<AskResult, RpcError>>,
    },
    /// 剪贴板粘贴结果（ctrl+v）：图片优先，其次纯文本；`None` = 空或读取失败。
    ClipboardPaste(Option<ClipboardPayload>),
    /// 本工作区的插件清单；同时刷新斜杠命令补全。
    Plugins(Vec<moc_protocol::methods::PluginInfo>),
    /// 当前工作区的 MCP 状态快照（由 `mcp/list`、`mcp/reconnect` 或 `mcp/status_updated` 投递）。
    McpStatus(moc_protocol::methods::McpStatusSnapshot),
    /// `/mcp` 命令的输出便签。
    McpReport {
        text: String,
        error: bool,
    },
    /// 插件斜杠命令的输出；`None` 表示执行失败，文本是给用户看的错误。
    PluginOutput {
        /// 命令名（不含斜杠），用于回显。
        name: String,
        text: String,
        error: bool,
    },
    /// 只读命令便签；带会话 ID，避免切换会话后把迟到回执写到别处。
    CommandNote {
        session_id: String,
        result: Result<String, moc_protocol::RpcCallError>,
    },
    /// `resource/inspect` 回执：`tokens` 与 `infos` 逐项对齐；无效引用为 `None`。
    RefInspection {
        session_id: String,
        tokens: Vec<String>,
        infos: Vec<Option<moc_protocol::ResourceRefInfo>>,
    },
    /// 当前会话的模型调用用量。
    Usage {
        /// 发起刷新时取的请求序号，用于丢弃乱序或跨会话迟到的旧回执。
        request: u64,
        result: moc_protocol::SessionUsageResult,
        /// 是否把明细写进转写（`/usage`）；状态栏刷新为后台静默。
        show: bool,
    },
    /// `/goal` 命令回执：更新 `app.goal` 并把渲染文本写进转写。
    GoalResult {
        goal: Option<moc_protocol::methods::GoalView>,
        text: String,
    },
    /// 工具列表读取完成。
    Tools {
        request: u64,
        result: anyhow::Result<Vec<moc_protocol::ToolDef>>,
    },
    /// 上下文估算完成；读取失败为 `None`（保留旧值，只结束在途状态）。
    ContextUsage(Option<ContextUsageResult>),
    /// 上下文正文读取完成。
    ContextContent {
        request: u64,
        session_id: String,
        result: anyhow::Result<moc_protocol::methods::ContextContentResult>,
    },
    ContextRead {
        request: u64,
        view_id: String,
        node_id: String,
        result: anyhow::Result<moc_protocol::methods::ContextReadResult>,
    },
    ContextCopied {
        request: u64,
        result: anyhow::Result<String>,
    },
    Sessions(Vec<moc_protocol::SessionInfo>),
    /// 历史展示页；`prepend=true` 时插入当前转写之前。
    HistoryPageLoaded {
        prepend: bool,
        result: anyhow::Result<moc_protocol::methods::SessionLoadPageResult>,
    },
    /// 会话回退选择器的数据加载结果。
    RewindLoaded(anyhow::Result<moc_protocol::methods::SessionLoadPageResult>),
    Loaded(
        moc_protocol::SessionInfo,
        Vec<crate::transcript::Entry>,
        bool,
        Option<String>,
        Vec<moc_protocol::methods::TodoPhase>,
        /// 只读打开：另一个 core 进程持有写租约。
        bool,
        /// 会话当前目标快照；`SessionLoadResult.goal`。
        Option<moc_protocol::methods::GoalView>,
    ),
    /// 会话回退/前滚完成；`is_redo` 区分向前滚（选中的是已回退节点，不还原到输入框）。
    Rewound {
        selected: moc_protocol::methods::TranscriptEntry,
        is_redo: bool,
        // 装箱收窄枚举：SessionLoadResult 比其余变体大 200+ 字节。
        result: Box<anyhow::Result<moc_protocol::SessionLoadResult>>,
    },
    /// 重新作答完成：ask 已按新答案落库，视图切到截断后的历史，随后续跑。
    Reasked {
        result: Box<anyhow::Result<moc_protocol::SessionLoadResult>>,
    },
    /// 会占住会话提示锁的前端操作收尾（模型切换、思考等级切换、手动压缩）。
    ///
    /// 先解除 [`crate::app::App::inflight_session_ops`] 忙标记，再继续派发队列。
    SessionControlSettled {
        session_id: String,
        /// 成功时的状态行提示。
        notice: Option<String>,
        /// `Ok(压缩失败原因)`：`None` 表示没压缩或压缩成功；`Err(失败原因)`：操作本身失败。
        result: Result<Option<String>, String>,
    },
    /// 切换模型需要压缩确认（`ask` 动作回报容量缺口）。
    ModelSwitchConfirm {
        session_id: String,
        selector: String,
        overflow: moc_protocol::methods::ModelSwitchOverflow,
    },
    /// resource/complete 返回；输入版本与 prefix 在 app 侧校验。
    ResourceCompletion {
        session_id: String,
        revision: u64,
        prefix: String,
        result: anyhow::Result<Vec<moc_protocol::ResourceCandidate>>,
    },
    /// 非模态异步操作的用户可见提示。
    Notice(String),
    /// 选择器加载失败。
    PickerError(String),
    /// git 分支就绪（statusline 异步刷新）。
    GitBranch(String),
    SubagentsLoaded(anyhow::Result<Vec<moc_protocol::methods::AgentInfo>>),
    /// 聚焦进入或返回的会话加载结果；`returning` 区分返回主会话。
    FocusLoaded {
        returning: bool,
        result: anyhow::Result<moc_protocol::methods::SessionLoadPageResult>,
    },
    SubagentOperation(anyhow::Result<crate::subagent::AgentOperationNotice>),
    /// 内联图片解码完成（后台线程 → 主线程）。
    ImagePrepared {
        key: crate::render::image::ImageKey,
        result: Result<crate::render::image::DecodedImage, String>,
    },
    /// 内联图片的缩放 / 量化 / 编码完成：本帧错过的那张图下一帧可以贴出来。
    ImageEncoded {
        key: crate::render::image::ImageKey,
    },
    /// 表格图表后台光栅化与编码完成（后台线程 → 主线程）。
    ChartEncoded {
        table: usize,
        image_id: u32,
        px: (u32, u32),
        payload: std::sync::Arc<crate::render::graphics::encode::Payload>,
    },
    /// 打开后台任务列表弹窗。
    OpenJobsModal(Vec<moc_protocol::methods::JobInfo>),
    /// workflow 审批请求：打开审批窗（可最小化成胶囊）。
    OpenWorkflowApproval(Box<moc_protocol::methods::WorkflowApproval>),
    /// 打开 workflow run 面板（快照来自 `session/workflow_run`）。
    OpenWorkflowRun(Box<moc_protocol::methods::WorkflowRunSnapshot>),
    /// 打开 run 列表（`/workflows`，`session/workflow_runs` 的结果）。
    OpenWorkflowRuns(Vec<moc_protocol::methods::WorkflowRunSummary>),
    /// `session/workflow_artifact` 的内容回执：写进打开的 run 面板查看区。
    WorkflowArtifactView {
        artifact_id: String,
        content: serde_json::Value,
    },
}

/// 剪贴板粘贴载荷：图片以 base64 承载，文本内联。
pub enum ClipboardPayload {
    Image { media_type: String, data: String },
    Text(String),
}

/// 一条内嵌连接。
pub struct EmbeddedConnection {
    pub client: ClientHandle,
    /// 流式更新使用有界队列；队列满时阻塞协议读循环，向 core 传播背压。
    pub updates: Receiver<UiUpdate>,
    /// 当前平台可用的沙盒模式，由 core 探测后下发。
    pub sandbox_modes: Vec<moc_protocol::SessionPermission>,
    server_connection: ServerConnection,
}

impl EmbeddedConnection {
    /// 关闭连接并等待 core 侧收尾。
    pub async fn shutdown(self) {
        // `close` 停读、排空出站并等到收尾完成
        self.client.close().await;
        drop(self.server_connection);
    }
}

/// 建立内嵌连接并注册全部处理器。
pub async fn connect_embedded(
    core: Arc<Core>,
    events: UnboundedSender<AppEvent>,
) -> anyhow::Result<EmbeddedConnection> {
    let (update_tx, update_rx) = channel(256);
    let sandbox_modes = core.sandbox_support().modes;
    let server = core.server(ServerOptions::default());
    let (frontend_side, server_connection) = server.connect(64 * 1024);

    let builder = ClientBuilder::new(ClientInfo {
        name: "moc-tui".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        frontend: "tui".into(),
    })
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests: true,
    });

    // 通知处理器在协议读循环内被顺序 await（保证事件有序），必须保持轻量：
    // 入队即返回，重活全部留给主循环。
    let update_events: Sender<UiUpdate> = update_tx.clone();
    let builder = builder.on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
        let events = update_events.clone();
        async move {
            if let Err(error) = events.send(UiUpdate::Session(params)).await {
                tracing::debug!(%error, "更新队列已关闭，丢弃通知");
            }
        }
    });
    let builder =
        builder.on_notification::<moc_protocol::BtwUpdateMethod, _, _>(move |params, _ctx| {
            let events = update_tx.clone();
            async move {
                if let Err(error) = events.send(UiUpdate::Btw(params)).await {
                    tracing::debug!(%error, "旁路更新队列已关闭，丢弃通知");
                }
            }
        });

    let skills_events = events.clone();
    let builder =
        builder.on_notification::<moc_protocol::SkillsProgress, _, _>(move |params, _ctx| {
            let events = skills_events.clone();
            async move {
                let _ = events.send(AppEvent::SkillsProgress(params));
            }
        });

    let mcp_events = events.clone();
    let builder = builder.on_notification::<moc_protocol::methods::McpStatusUpdated, _, _>(
        move |params, _ctx| {
            let events = mcp_events.clone();
            async move {
                let _ = events.send(AppEvent::McpStatus(params));
            }
        },
    );

    let permission_events = events.clone();
    let builder = builder.on_request::<SessionRequestPermission, _, _>(
        move |params, ctx: ClientRequestContext| {
            let events = permission_events.clone();
            let cancel = ctx.cancel;
            async move {
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                if events
                    .send(AppEvent::Permission {
                        params,
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    return Err(RpcError::of(RpcErrorCode::RequestCancelled));
                }
                select_reply(reply_rx, cancel).await
            }
        },
    );

    let ask_events = events.clone();
    let builder =
        builder.on_request::<SessionRequestAsk, _, _>(move |params, ctx: ClientRequestContext| {
            let events = ask_events.clone();
            let cancel = ctx.cancel;
            async move {
                let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
                if events
                    .send(AppEvent::Ask {
                        params,
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    return Err(RpcError::of(RpcErrorCode::RequestCancelled));
                }
                select_reply(reply_rx, cancel).await
            }
        });

    let (client, handshake) = builder
        .connect(frontend_side)
        .await
        .context(t!("tui.err.handshake"))?;
    anyhow::ensure!(
        handshake.server.name == "moc-core",
        "{}",
        t!(
            "tui.err.builtin_unavail_fmt",
            name = handshake.server.name.as_str()
        )
    );
    Ok(EmbeddedConnection {
        client,
        updates: update_rx,
        sandbox_modes,
        server_connection,
    })
}

/// 等待 UI 答复或取消：取消（前端 cancel、连接断开、server 关闭）时回协议取消码。
async fn select_reply<T>(
    reply_rx: tokio::sync::oneshot::Receiver<Result<T, RpcError>>,
    cancel: CancellationToken,
) -> Result<T, RpcError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(RpcError::of(RpcErrorCode::RequestCancelled)),
        answer = reply_rx => {
            answer.unwrap_or_else(|_| Err(RpcError::of(RpcErrorCode::RequestCancelled)))
        }
    }
}
