#![allow(dead_code)]

// 共享测试 fixture：全部集成测试合并为单 target 后只编译一份，部分模块未用属正常
// （与 moc-protocol/tests/support 同一写法）。
//
// mock 上游一律用 `MockServer::builder().start()` 创建专属服务器：`MockServer::start()`
// 走 wiremock 的全局对象池，同一测试进程内并发的用例会共用池化实例与 mock 表，
// 实测会把别的用例的 mock 应答到当前用例（压缩摘要随机串台）。
pub mod content;
pub mod recovery;
pub mod steering;

use moc_core::{Core, CoreConfig, PtcWorkerCommand};
use moc_protocol::{ClientBuilder, ClientHandle, ServerConnection, methods::*, transport};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

pub struct Harness {
    pub root: tempfile::TempDir,
    pub core: Arc<Core>,
    pub client: ClientHandle,
    pub updates: Arc<Mutex<Vec<SessionUpdate>>>,
    pub events: tokio::sync::broadcast::Sender<SessionUpdate>,
    pub server: moc_core::CoreServer,
    pub connection: ServerConnection,
}

impl Harness {
    pub async fn new(url: &str, api: &str, extra: &str) -> Self {
        Self::with_roles(url, api, "test/gpt-test:off", "test/gpt-test:off", extra).await
    }

    /// 指定主模型与计划模型角色的测试内核。
    ///
    /// `plan` 传 `none` 表示进入计划模式不切换模型；`extra` 追加在配置末尾，只能
    /// 新增表，不能重复定义已有的表。
    pub async fn with_roles(url: &str, api: &str, default: &str, plan: &str, extra: &str) -> Self {
        let support = moc_core::sandbox::detect();
        if !support
            .modes
            .contains(&moc_protocol::SessionPermission::Workspace)
            && !extra.contains("[sandbox]")
        {
            let extra = format!("[sandbox]\ndefault_mode='full'\n{extra}");
            return Self::with_sandbox_support(url, api, default, plan, &extra, support).await;
        }
        Self::with_sandbox_support(url, api, default, plan, extra, support).await
    }

    /// 与 [`Self::with_roles`] 相同，但显式注入沙盒能力，避免测试依赖宿主机 runner。
    pub async fn with_sandbox_support(
        url: &str,
        api: &str,
        default: &str,
        plan: &str,
        extra: &str,
        sandbox_support: moc_core::sandbox::SandboxSupport,
    ) -> Self {
        moc_core::i18n::init("zh");
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cwd = root.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(home.join("config.toml"), format!(
            "language='zh'\n[models.roles]\ndefault='{default}'\nexplore='{default}'\nplan='{plan}'\ntitle='local'\n\
             [providers.test]\napi='{api}'\nbase_url='{url}/v1'\napi_key=''\nretry={{max_attempts=1,max_backoff_secs=0.001}}\n\
             [providers.test.models.gpt-test]\ncontext_window=1000000\nmax_output_tokens=4096\n\
             [context_files]\nenabled=false\n{extra}\n"
        )).unwrap();
        let core = Core::new_with_sandbox_support(
            CoreConfig {
                home,
                cwd,
                // .agents 用户级约定挂到隔离目录，不扫宿主机的 ~/.agents。
                user_home: Some(root.path().join("userhome")),
                overlays: vec![],
                session_dir: Some(root.path().join("sessions")),
                client: moc_llm::Client::new(),
                // PTC worker 内嵌在 moc 中：需要 moc 可执行文件路径。
                ptc_worker: moc_test_bin().map(|program| PtcWorkerCommand {
                    program,
                    args: vec!["--ptc-worker".into()],
                }),
            },
            sandbox_support,
        )
        .unwrap();
        Self::build(root, core).await
    }

    /// 带 ask 能力的内核，用于交互测试。
    pub async fn with_ask_support(url: &str, api: &str, extra: &str) -> Self {
        Self::with_ask_support_roles(url, api, "test/gpt-test:off", "test/gpt-test:off", extra)
            .await
    }

    pub async fn with_ask_support_roles(
        url: &str,
        api: &str,
        default: &str,
        plan: &str,
        extra: &str,
    ) -> Self {
        let (root, core) = Self::core_with(url, api, default, plan, extra);
        Self::build_with_ask(root, core).await
    }

    fn core_with(
        url: &str,
        api: &str,
        default: &str,
        plan: &str,
        extra: &str,
    ) -> (tempfile::TempDir, Arc<Core>) {
        moc_core::i18n::init("zh");
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let cwd = root.path().join("work");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let support = moc_core::sandbox::detect();
        let sandbox_default = if !support
            .modes
            .contains(&moc_protocol::SessionPermission::Workspace)
            && !extra.contains("[sandbox]")
        {
            "[sandbox]\ndefault_mode='full'\n"
        } else {
            ""
        };
        std::fs::write(home.join("config.toml"), format!(
            "language='zh'\n[models.roles]\ndefault='{default}'\nexplore='{default}'\nplan='{plan}'\ntitle='local'\n\
             [providers.test]\napi='{api}'\nbase_url='{url}/v1'\napi_key=''\nretry={{max_attempts=1,max_backoff_secs=0.001}}\n\
             [providers.test.models.gpt-test]\ncontext_window=1000000\nmax_output_tokens=4096\n\
             [context_files]\nenabled=false\n{sandbox_default}{extra}\n"
        )).unwrap();
        let core = Core::new_with_sandbox_support(
            CoreConfig {
                home,
                cwd,
                // .agents 用户级约定挂到隔离目录，不扫宿主机的 ~/.agents。
                user_home: Some(root.path().join("userhome")),
                overlays: vec![],
                session_dir: Some(root.path().join("sessions")),
                client: moc_llm::Client::new(),
                ptc_worker: moc_test_bin().map(|program| PtcWorkerCommand {
                    program,
                    args: vec!["--ptc-worker".into()],
                }),
            },
            support,
        )
        .unwrap();
        (root, core)
    }

    async fn build_with_ask(root: tempfile::TempDir, core: Arc<Core>) -> Self {
        let server = core.server(moc_protocol::ServerOptions::default());
        let (server_side, client_side) = transport::duplex(65536);
        let connection = server.spawn(server_side);
        let updates = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&updates);
        let (events, _) = tokio::sync::broadcast::channel(1024);
        let notifications = events.clone();
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "验收".into(),
            version: "1".into(),
            frontend: "test".into(),
        })
        .capabilities(ClientCapabilities {
            permission_requests: true,
            ask_requests: true,
        })
        .on_notification::<SessionUpdateMethod, _, _>(move |params, _| {
            output.lock().push(params.update.clone());
            let _ = notifications.send(params.update);
            std::future::ready(())
        })
        .connect(client_side)
        .await
        .unwrap();
        Self {
            root,
            core,
            client,
            updates,
            events,
            server,
            connection,
        }
    }

    async fn build(root: tempfile::TempDir, core: Arc<Core>) -> Self {
        Self::build_for(root, core, "test").await
    }

    pub async fn for_frontend(frontend: &str, url: &str, extra: &str) -> Self {
        let (root, core) =
            Self::core_with(url, "openai_chat", "test/gpt-test:off", "inherit", extra);
        Self::build_for(root, core, frontend).await
    }

    pub(super) async fn build_for(
        root: tempfile::TempDir,
        core: Arc<Core>,
        frontend: &str,
    ) -> Self {
        let server = core.server(moc_protocol::ServerOptions::default());
        let (server_side, client_side) = transport::duplex(65536);
        let connection = server.spawn(server_side);
        let updates = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&updates);
        let (events, _) = tokio::sync::broadcast::channel(1024);
        let notifications = events.clone();
        let (client, _) = ClientBuilder::new(ClientInfo {
            name: "验收".into(),
            version: "1".into(),
            frontend: frontend.into(),
        })
        .capabilities(ClientCapabilities {
            permission_requests: false,
            ask_requests: false,
        })
        .on_notification::<SessionUpdateMethod, _, _>(move |params, _| {
            output.lock().push(params.update.clone());
            let _ = notifications.send(params.update);
            std::future::ready(())
        })
        .connect(client_side)
        .await
        .unwrap();
        Self {
            root,
            core,
            client,
            updates,
            events,
            server,
            connection,
        }
    }

    pub async fn session(&self, engine: SessionEngine) -> String {
        let options = self
            .client
            .call::<moc_protocol::SessionPermissionOptions>(Default::default())
            .await
            .unwrap();
        let permission = if options
            .modes
            .iter()
            .any(|item| item.mode == options.default_mode && item.available)
        {
            options.default_mode
        } else {
            moc_protocol::SessionPermission::Full
        };
        let id = self
            .client
            .call::<SessionNew>(SessionNewParams {
                permission: Some(permission),
                policy_version: Some(options.version),
                cwd: None,
                model: None,
                title: None,
                engine,
                plan_active: false,
                grill: Default::default(),
                fast_mode: false,
            })
            .await
            .unwrap()
            .id;
        attach_control(&self.client, &id).await;
        id
    }

    /// 会话直接带 plan 模式创建。
    pub async fn session_plan(&self, engine: SessionEngine) -> String {
        let options = self
            .client
            .call::<moc_protocol::SessionPermissionOptions>(Default::default())
            .await
            .unwrap();
        let permission = if options
            .modes
            .iter()
            .any(|item| item.mode == options.default_mode && item.available)
        {
            options.default_mode
        } else {
            moc_protocol::SessionPermission::Full
        };
        let id = self
            .client
            .call::<SessionNew>(SessionNewParams {
                permission: Some(permission),
                policy_version: Some(options.version),
                cwd: None,
                model: None,
                title: None,
                engine,
                plan_active: true,
                grill: Default::default(),
                fast_mode: false,
            })
            .await
            .unwrap()
            .id;
        attach_control(&self.client, &id).await;
        id
    }

    pub async fn prompt(&self, id: &str, text: &str) -> PromptResult {
        self.client
            .call::<SessionPrompt>(PromptParams {
                session_id: id.into(),
                input: vec![InputPart::Text { text: text.into() }],
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .unwrap()
    }

    pub async fn load(&self, id: &str) -> SessionLoadResult {
        self.client
            .call::<SessionLoad>(SessionLoadParams {
                omit_auxiliary: false,
                session_id: id.into(),
                max_entries: None,
                read_only: false,
            })
            .await
            .unwrap()
    }

    /// 从另一实例验证写租约仍被持有；调用方应在自身 load 可能重取租约之前检查。
    pub async fn assert_write_lease_held(&self, id: &str) {
        let observer =
            moc_core::session::SessionTable::new(self.root.path().join("sessions"), true);
        let loaded = observer.load(id, None).await.expect("另一实例可只读加载");
        assert_eq!(
            loaded.session.lock.map(|lock| lock.pid),
            Some(std::process::id()),
            "原实例应继续持有写租约"
        );
        let record = observer.get(id).await.expect("取得只读会话");
        assert!(
            matches!(
                observer.ensure_write_lease(id, &record, "test").await,
                Err(moc_core::CoreError::Session(_))
            ),
            "另一实例不得抢占写租约"
        );
    }

    /// 重建 Core 与连接，保留会话目录，验证恢复不依赖内存注册表。
    pub async fn restart(self) -> Self {
        self.restart_for("test").await
    }

    pub async fn restart_for(self, frontend: &str) -> Self {
        self.server.shutdown();
        self.connection.wait().await;
        self.core.shutdown().await;
        drop(self.server);
        drop(self.client);
        drop(self.core);
        let core = Core::new(CoreConfig {
            home: self.root.path().join("home"),
            cwd: self.root.path().join("work"),
            user_home: Some(self.root.path().join("userhome")),
            session_dir: Some(self.root.path().join("sessions")),
            ptc_worker: moc_test_bin().map(|program| PtcWorkerCommand {
                program,
                args: vec!["--ptc-worker".into()],
            }),
            ..Default::default()
        })
        .unwrap();
        Self::build_for(self.root, core, frontend).await
    }
    pub async fn close(self) {
        self.server.shutdown();
        self.connection.wait().await;
        self.core.shutdown().await;
    }
}

/// 为测试连接以 `control` 模式附着指定会话（不含历史页），以便接收该会话的 `session/update` 通知。
pub async fn attach_control(client: &ClientHandle, session_id: &str) -> SessionAttachResult {
    client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: session_id.into(),
            mode: SessionAttachMode::Control,
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            redo_page: None,
            plan_page: None,
            full_messages: false,
            chat_preview: false,
            include_side_data: false,
        })
        .await
        .unwrap()
}

pub fn text_stream(text: &str) -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "id":"response","model":"gpt-test",
            "choices":[{"index":0,"delta":{"role":"assistant","content":text},"finish_reason":"stop"}]
        })
    )
}

/// Anthropic Messages 的最简文本流：一个文本块，正常收尾。
pub fn anthropic_text_stream(text: &str) -> String {
    let frame = |name: &str, data: Value| format!("event: {name}\ndata: {data}\n\n");
    [
        frame(
            "message_start",
            json!({"type":"message_start","message":{"id":"msg_1","model":"gpt-test","usage":{"input_tokens":1,"output_tokens":1}}}),
        ),
        frame(
            "content_block_start",
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        ),
        frame(
            "content_block_delta",
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        ),
        frame("content_block_stop", json!({"type":"content_block_stop","index":0})),
        frame(
            "message_delta",
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
        ),
        frame("message_stop", json!({"type":"message_stop"})),
    ]
    .concat()
}

pub fn tool_stream(calls: Vec<(&str, &str, Value)>) -> String {
    let calls: Vec<_> = calls.into_iter().enumerate().map(|(index, (id, name, args))| json!({
        "index":index,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}
    })).collect();
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "id":"tools","model":"gpt-test","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":calls},"finish_reason":"tool_calls"}]
        })
    )
}

/// 依次返回预设的工具调用，调用用尽后以文本结束对话。
pub async fn mount_tool_rounds<const N: usize>(upstream: &MockServer, rounds: [String; N]) {
    let replies = Mutex::new(rounds.into_iter());
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let reply = replies.lock().next().unwrap_or_else(|| text_stream("完成"));
            ResponseTemplate::new(200).set_body_raw(reply, "text/event-stream")
        })
        .mount(upstream)
        .await;
}

pub fn complete(text: &str) -> Value {
    json!({"id":"summary","model":"gpt-test","choices":[{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}]})
}

/// soft 压缩可接受的 checkpoint：段落齐全、长度过线；`marker` 用于断言正文来源。
pub fn soft_checkpoint(marker: &str) -> String {
    let mut body = String::from(marker);
    body.push('\n');
    for section in [
        "Primary Request and Intent",
        "Key Technical Concepts",
        "Decisions and Rejected Options",
        "Files and Code",
        "Errors and Fixes",
        "Pending Jobs",
        "Plan Status",
        "Current Work",
        "Next Step",
        "Critical Context",
    ] {
        body.push_str("## ");
        body.push_str(section);
        body.push('\n');
    }
    for index in 0..40 {
        body.push_str(&format!(
            "第 {index} 条工程细节：公开输出与决策保持不变。\n"
        ));
    }
    body
}

/// 剪枝类压缩用例的长工具输出标记：剪枝前必须出现在 `read` 结果里，剪枝后消失。
pub const PRUNE_MARKER: &str = "PRUNE-ME-OMEGA";

/// 挂载「首轮按 `read` 读取长文件、随后收尾」的 chat 上游。
///
/// 非流式请求返回 `summary`（压缩摘要）：留空会让 soft 压缩以空摘要失败，
/// 用于验证压缩链的失败分支。`long_file` 需要事先写入超过剪枝阈值的内容。
pub async fn mount_read_round(upstream: &MockServer, long_file: &std::path::Path, summary: &str) {
    let path = long_file.to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let summary = summary.to_owned();
    Mock::given(method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if body["stream"] != true {
                return ResponseTemplate::new(200).set_body_json(complete(&summary));
            }
            let has_tool_result = body["messages"]
                .as_array()
                .is_some_and(|messages| messages.iter().any(|message| message["role"] == "tool"));
            if counter.fetch_add(1, Ordering::SeqCst) == 0 && !has_tool_result {
                return ResponseTemplate::new(200).set_body_raw(
                    tool_stream(vec![("read_long", "read", json!({ "path": path.clone() }))]),
                    "text/event-stream",
                );
            }
            ResponseTemplate::new(200).set_body_raw(text_stream("已读取"), "text/event-stream")
        })
        .mount(upstream)
        .await;
}

/// 从会话加载结果里取出全部工具结果正文。
pub fn tool_result_texts(loaded: &SessionLoadResult) -> Vec<String> {
    loaded
        .entries
        .iter()
        .flat_map(|entry| {
            entry
                .message
                .tool_results()
                .map(|result| result.content.clone())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// 读取磁盘上的 transcript entries。
pub async fn transcript_entries(
    harness: &Harness,
    session_id: &str,
) -> Vec<moc_core::session::entries::Entry> {
    let store = moc_core::session::store::SessionStore::new(harness.root.path().join("sessions"));
    let paths = store
        .find(session_id)
        .await
        .expect("查找会话")
        .expect("会话已落盘");
    store.read_entries(&paths).await.expect("读取 JSONL")
}

/// moc 可执行文件路径：PTC worker 由测试宿主以子进程拉起，需要真二进制。
///
/// 解析顺序：`MOC_TEST_BIN` → `CARGO_BIN_EXE_moc`（moc-cli 自身测试时由 cargo 注入）
/// → `<target>/debug/moc` 现成产物 → `cargo build -p moc-cli --bin moc` 构建一次。
/// 都失败返回 None，测试按惯例 skip。
pub fn moc_test_bin() -> Option<std::path::PathBuf> {
    use std::sync::OnceLock;
    static BIN: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("MOC_TEST_BIN").map(std::path::PathBuf::from) {
            return Some(p);
        }
        if let Some(p) = option_env!("CARGO_BIN_EXE_moc").map(std::path::PathBuf::from)
            && p.exists()
        {
            return Some(p);
        }
        // 工作区根 = crates/moc-core 的上两级；尊重 CARGO_TARGET_DIR。
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)?
            .to_path_buf();
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join("target"));
        let bin = target
            .join("debug")
            .join(if cfg!(windows) { "moc.exe" } else { "moc" });
        if bin.exists() {
            return Some(bin);
        }
        let built =
            std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
                .args(["build", "-p", "moc-cli", "--bin", "moc"])
                .current_dir(&root)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        (built && bin.exists()).then_some(bin)
    })
    .clone()
}

/// 门控应答：匹配到的响应被掐在 wiremock 应答闭包里直到 [`Gate::open`]，
/// 替代 `set_delay`/`sleep` 猜时序。open 后保持放行，可同时掐住多个响应。
///
/// `wait` 在 wiremock 自己的工作线程里走条件变量阻塞；60s 超时保证测试忘
/// 放行时只是变慢而不是死锁。
#[derive(Clone, Default)]
pub struct Gate {
    state: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Gate {
    pub fn new() -> Self {
        Self::default()
    }
    /// 放行：正在等待与之后到达的响应都直接通过。
    pub fn open(&self) {
        let (lock, condvar) = &*self.state;
        *lock.lock().expect("门闩未中毒") = true;
        condvar.notify_all();
    }
    /// 供 respond_with 闭包调用：阻塞至 open 或 60s 超时。
    pub fn wait(&self) {
        let (lock, condvar) = &*self.state;
        let mut open = lock.lock().expect("门闩未中毒");
        while !*open {
            let (guard, timeout) = condvar
                .wait_timeout(open, std::time::Duration::from_secs(60))
                .expect("门闩未中毒");
            open = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }
}

/// 需要 moc 二进制的测试入口守卫：解析不到时打印原因并跳过。
pub fn require_moc_bin(suite: &str) -> bool {
    if moc_test_bin().is_none() {
        eprintln!(
            "skip {suite}: 无法定位 moc 可执行文件（设 MOC_TEST_BIN 或先 cargo build -p moc-cli）"
        );
        return false;
    }
    true
}
