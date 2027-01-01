//! 协议桥：内嵌 core 的 JSON-RPC 连接与 UI 事件流。
//!
//! 连接样板与 moc-cli REPL 共用 `CoreServer` + `ClientBuilder`，区别只在：
//! 通知处理器不做渲染，只把事件转投 UI 队列；
//! 授权与提问经 `SessionUpdate::InteractionRequested` 进入主循环，
//! 答复通过 `session/interaction_reply` 回传 Core。

use std::sync::Arc;

use anyhow::Context;
use moc_i18n::t;
use moc_protocol::{
    ClientBuilder, ClientHandle, ClientInfo, RpcError, ServerConnection, ServerOptions,
    methods::{
        AskParams, AskResult, ClientCapabilities, ContextUsageResult, PermissionRequestParams,
        PermissionResult, SessionUpdateMethod, SessionUpdateParams,
    },
};
use moc_shared::host::TuiHost;
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender, channel};

/// 会话更新有界背压队列；旁路问答事件经 `SessionUpdate::BtwEvent` 下发。
///
/// 队列容量固定为 256；`SessionUpdateParams` 是热路径上的逐 delta 消息，
/// 装箱会让每次增量多一次分配，因此按值存放。队列上界固定，整体内存有界。
pub enum UiUpdate {
    Session(SessionUpdateParams),
}

/// UI 事件队列承载的消息。
pub enum AppEvent {
    ShellChecked {
        generation: u64,
        refresh: bool,
        report: Option<moc_protocol::ShellReport>,
    },
    Personal(
        tokio::sync::mpsc::Sender<serde_json::Value>,
        serde_json::Value,
    ),
    /// 长消息后台布局完成，唤醒下一帧读取其结果。
    LayoutReady,
    Queue(Box<crate::queue::Reply>),
    Swarm(Box<crate::event::swarm::Reply>),
    Boost(Box<crate::event::boost::Reply>),
    Turbo(Box<crate::event::turbo::Reply>),
    SkillsCompacted(anyhow::Result<moc_protocol::SkillsCompactResult>),
    SkillsProgress(moc_protocol::SkillsCompactSnapshot),
    /// 会话 `session/attach` 订阅已建立；先于 `Loaded`/`FocusLoaded` 投递以登记订阅 ID。
    SessionAttached {
        session_id: String,
        subscription_id: String,
        main_operation_id: Option<String>,
        queue: Option<moc_protocol::QueueSnapshot>,
        pending_interactions: Vec<moc_protocol::PendingInteraction>,
        recoverable: Option<moc_protocol::methods::RecoverableWorkSummary>,
        swarm: Option<moc_protocol::methods::SwarmSummary>,
        boost: Option<moc_protocol::BoostSummary>,
        turbo: Option<moc_protocol::TurboSummary>,
        last_outcome: Option<moc_protocol::methods::OperationOutcomeSummary>,
        grill_decisions: Vec<moc_protocol::methods::GrillDecision>,
        last_review: Option<Box<moc_protocol::PlanReviewSummary>>,
        fusion_pending: bool,
    },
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
    PlanContract(String, u64, moc_protocol::SessionPlanContractResult),
    PlanAudits(
        String,
        u64,
        anyhow::Result<moc_protocol::SessionPlanReviewsResult>,
    ),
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
    /// 服务端扇出的在线价格目录更新通知。
    PricingUpdated(moc_protocol::methods::PricingCatalogStatus),
    /// `/usage pricing` 与 `/usage refresh` 的输出便签。
    PricingReport {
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
    WorktreesLoaded {
        all_repos: bool,
        result: anyhow::Result<moc_protocol::methods::WorkspaceWorktreeListResult>,
    },
    WorktreeSessionUpdated {
        session: moc_protocol::SessionInfo,
        notice: String,
    },
    WorktreeRolledBack {
        deleted_session_id: String,
    },
    WorktreeOverview(Box<moc_protocol::WorkspaceWorktreeListResult>),
    WorktreeGcCompleted(anyhow::Result<moc_protocol::methods::WorkspaceWorktreeGcResult>),
    WorktreeRemoved(anyhow::Result<moc_protocol::methods::WorkspaceWorktreeRemoveResult>),
    SwarmCleanup {
        session_id: String,
        action: moc_protocol::SwarmCleanupAction,
        result: anyhow::Result<moc_protocol::WorkspaceSwarmCleanupResult>,
    },
    /// 历史展示页；`prepend=true` 时插入当前转写之前。
    HistoryPageLoaded {
        prepend: bool,
        result: anyhow::Result<moc_protocol::methods::SessionLoadPageResult>,
    },
    /// 会话回退选择器的数据加载结果。
    RewindLoaded(anyhow::Result<moc_protocol::methods::SessionLoadPageResult>),
    Loaded(
        moc_protocol::SessionInfo,
        usize,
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
    /// 会话分叉完成：加载新分叉会话首页，并可选携带回填到输入框的用户消息。
    Forked {
        from_rewind_modal: bool,
        result: Box<
            anyhow::Result<(
                moc_protocol::SessionLoadResult,
                Option<moc_protocol::methods::TranscriptEntry>,
            )>,
        >,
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
    /// 无正文的模式切换失败；成功由 PlanModeChanged / GrillChanged 确认。
    PlanModeFailed {
        session_id: String,
        message: String,
    },
    /// 只在用户主动切换权限成功后更新偏好；恢复会话、清空授权不触发。
    RememberYolo(bool),
    PermissionFailed {
        generation: u64,
        session: Option<String>,
        error: String,
    },
    ChooseInitialPermission {
        generation: u64,
        params: moc_protocol::SessionNewParams,
        options: moc_protocol::SessionPermissionOptionsResult,
    },
    PermissionOptions {
        generation: u64,
        session: Option<String>,
        open: bool,
        result: Result<moc_protocol::SessionPermissionOptionsResult, String>,
    },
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
}

/// 剪贴板粘贴载荷：图片以 base64 承载，文本内联。
pub enum ClipboardPayload {
    Image { media_type: String, data: String },
    Text(String),
}

/// 一条内嵌连接。
pub struct EmbeddedConnection {
    pub client: ClientHandle,
    pub session_queue: bool,
    /// 流式更新使用有界队列；队列满时阻塞协议读循环，向 core 传播背压。
    pub updates: Receiver<UiUpdate>,
    /// 当前平台可用的沙盒模式，由 core 探测后下发。
    pub sandbox: moc_shared::sandbox::SandboxSupport,
    /// 内嵌宿主句柄（供 `/doctor` 等本机探测调用，无需 TUI 直接依赖重型 crate）。
    pub host: Arc<dyn TuiHost>,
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

/// 新会话优先遵从项目的沙盒范围。仅在默认 Full 下恢复本前端记住的 YOLO 开关。
pub(crate) async fn new_session(
    client: &ClientHandle,
    yolo: bool,
    mut params: moc_protocol::SessionNewParams,
) -> Result<moc_protocol::SessionInfo, moc_protocol::RpcCallError> {
    use moc_protocol::SessionPermission::{Full, Yolo};
    if params.policy_version.is_none() {
        let opts = client
            .call::<moc_protocol::SessionPermissionOptions>(
                moc_protocol::SessionPermissionOptionsParams {
                    cwd: params.cwd.clone(),
                    session_id: None,
                },
            )
            .await?;
        let initial = opts.opening_mode();
        params.policy_version = Some(opts.version);
        params
            .permission
            .get_or_insert(if yolo && opts.default_mode == Full {
                Yolo
            } else {
                initial
            });
    }
    client.call::<moc_protocol::SessionNew>(params).await
}

/// 建立内嵌连接并注册全部处理器。
pub async fn connect_embedded(
    core: Arc<dyn TuiHost>,
    events: UnboundedSender<AppEvent>,
) -> anyhow::Result<EmbeddedConnection> {
    let (update_tx, update_rx) = channel(256);
    let sandbox = core.sandbox_support();
    let server = core.server(ServerOptions::default());
    let (frontend_side, server_connection) = server.connect(64 * 1024);

    let builder = ClientBuilder::new(ClientInfo {
        name: "moc-tui".into(),
        version: moc_shared::version().into(),
        frontend: "tui".into(),
    })
    .request_startup_tip(true)
    .capabilities(ClientCapabilities {
        permission_requests: true,
        ask_requests: true,
    });

    // 通知处理器在协议读循环内被顺序 await（保证事件有序），必须保持轻量：
    // 入队即返回，重活全部留给主循环。
    let update_events: Sender<UiUpdate> = update_tx;
    let builder = builder.on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
        let events = update_events.clone();
        async move {
            if let Err(error) = events.send(UiUpdate::Session(params)).await {
                tracing::debug!(%error, "更新队列已关闭，丢弃通知");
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

    let pricing_events = events;
    let builder = builder.on_notification::<moc_protocol::methods::PricingUpdated, _, _>(
        move |params, _ctx| {
            let events = pricing_events.clone();
            async move {
                let _ = events.send(AppEvent::PricingUpdated(params));
            }
        },
    );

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
        session_queue: handshake.capabilities.session_queue,
        updates: update_rx,
        sandbox,
        host: core,
        server_connection,
    })
}
