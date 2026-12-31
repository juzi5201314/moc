//! TUI 与真实 Core 的端到端集成测试（从 `moc-tui` 迁出以解耦单测编译依赖）。

use moc_core::{Core, CoreConfig};
use moc_protocol::{
    ConfigGet, ConfigGetParams, InputPart, PromptParams, SessionEngine, SessionLoad,
    SessionLoadParams, SessionNew, SessionNewParams, SessionPrompt, SessionUpdate,
};
use moc_tui::DetailLevel;
use moc_tui::app::App;
use moc_tui::modal::Modal;
use moc_tui::protocol::{AppEvent, EmbeddedConnection, UiUpdate, connect_embedded};
use moc_tui::render;
use moc_tui::test_support::crossterm::event::{
    KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use moc_tui::test_support::ratatui;
use moc_tui::test_support::{
    apply_context_content, apply_update, apply_update_and_refresh, attach_session, commit_prompt,
    execute_command, handle_key, handle_modal_key, handle_mouse_with_connection, refresh_usage,
};
use moc_tui::theme::Theme;
use tokio::sync::mpsc::unbounded_channel;

/// 搭一个连到真 core 的 app，并把事件接收端一并交出（用例要观察回执）。
async fn app_with_core() -> (
    std::sync::Arc<Core>,
    EmbeddedConnection,
    App,
    tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    tempfile::TempDir,
) {
    moc_i18n::set_locale("zh");

    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "language='zh'\n[models.roles]\ndefault='test/model'\n[providers.test]\napi='openai_chat'\nbase_url='http://127.0.0.1:9/v1'\n[providers.test.models.model]\ncontext_window=200000\n[context_files]\nenabled=false\n[skills]\nenabled=false\n[sandbox]\ndefault_mode='full'\n",
    )
    .unwrap();
    let core = Core::new(CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    })
    .unwrap();
    let (events, receiver) = unbounded_channel();
    let connection = connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let session = connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap();
    let mut app = App::new(Theme::global(), events);
    app.session = Some(session);
    (core, connection, app, receiver, root)
}

/// 画一帧整屏 UI，让鼠标命中几何与真实绘制同源。
fn draw_frame(
    app: &mut App,
    width: u16,
    height: u16,
) -> ratatui::Terminal<ratatui::backend::TestBackend> {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    let mut view = render::ScrollbackView::new();
    terminal
        .draw(|frame| render::draw(frame, app, &mut view))
        .unwrap();
    terminal
}

/// 左键单击事件。
fn left_click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// 门控压缩摘要响应：掐住 wiremock 应答直到 [`Hold::open`]，让压缩的在飞
/// 窗口由测试显式决定，替代固定毫秒延迟。
#[derive(Clone, Default)]
struct Hold {
    state: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Hold {
    fn open(&self) {
        let (lock, condvar) = &*self.state;
        *lock.lock().expect("门闩未中毒") = true;
        condvar.notify_all();
    }
    /// wiremock 应答闭包内调用：阻塞至 open，60 秒超时防止忘记放行时死锁。
    fn wait(&self) {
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

/// 「切换并压缩 / 手动压缩」流程的测试内核：摘要响应由 [`Hold`] 掐住，
/// 让压缩在飞期间有可观测窗口。
struct SlowCompactionHarness {
    upstream: wiremock::MockServer,
    gate: Hold,
    _root: tempfile::TempDir,
    core: std::sync::Arc<Core>,
    connection: EmbeddedConnection,
    events: tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    app: App,
    session: String,
}

impl SlowCompactionHarness {
    async fn new() -> Self {
        moc_i18n::set_locale("zh");
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };

        let upstream = MockServer::builder().start().await;
        let gate = Hold::default();
        let held = gate.clone();
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(move |request: &wiremock::Request| {
                let body: serde_json::Value =
                    serde_json::from_slice(&request.body).expect("请求 JSON");
                if body["stream"] == true {
                    if body.to_string().contains("阻塞第一轮") {
                        held.wait();
                    }
                    ResponseTemplate::new(200).set_body_raw(
                        "data: {\"id\":\"reply\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"答复\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                        "text/event-stream",
                    )
                } else {
                    held.wait();
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "id": "summary",
                        "choices": [{
                            "index": 0,
                            "message": {"role": "assistant", "content": "检查点"},
                            "finish_reason": "stop"
                        }]
                    }))
                }
            })
            .mount(&upstream)
            .await;
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("config.toml"), format!(
            "language='zh'\n[models.roles]\ndefault='test/model:off'\n[providers.test]\napi='openai_chat'\nbase_url='{}'\n[providers.test.models.model]\ncontext_window=100000\n[providers.test.models.tiny]\ncontext_window=1000\nmax_output_tokens=4096\n[compaction]\nauto=false\nmethod='moc'\n[context_files]\nenabled=false\n[skills]\nenabled=false\n[sandbox]\ndefault_mode='full'\n",
            upstream.uri(),
        )).unwrap();
        let core = Core::new(CoreConfig {
            home: root.path().to_owned(),
            cwd: root.path().to_owned(),
            user_home: Some(root.path().join("userhome")),
            overlays: Vec::new(),
            session_dir: Some(root.path().join("sessions")),
            client: Default::default(),
            ptc_worker: None,
        })
        .unwrap();
        let (events, events_rx) = unbounded_channel();
        let connection = connect_embedded(core.clone(), events.clone())
            .await
            .unwrap();
        let mut app = App::new(Theme::global(), events);
        let session = connection
            .client
            .call::<SessionNew>(SessionNewParams {
                permission: None,
                policy_version: None,
                cwd: None,
                model: None,
                title: None,
                engine: SessionEngine::Standard,
                plan_active: false,
                grill: Default::default(),
                fast_mode: false,
                worktree: None,
            })
            .await
            .unwrap();
        let id = session.id.clone();
        app.session = Some(session);
        app.models = connection
            .client
            .call::<ConfigGet>(ConfigGetParams {})
            .await
            .unwrap()
            .models;
        // 压缩需要可摘要的历史。
        connection
            .client
            .call::<SessionPrompt>(PromptParams {
                session_id: id.clone(),
                input: vec![InputPart::Text {
                    text: "你好".into(),
                }],
                mode: None,
                enter_plan: false,
                enter_goal: false,
                grill: None,
                agent_message: None,
                goal_round: None,
                max_turns: None,
            })
            .await
            .unwrap();
        Self {
            upstream,
            gate,
            _root: root,
            core,
            connection,
            events: events_rx,
            app,
            session: id,
        }
    }

    /// 等到第一个满足条件的事件，丢弃无关事件。
    async fn next_event(&mut self, matches: impl Fn(&AppEvent) -> bool) -> AppEvent {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let event = self.events.recv().await.expect("事件流未关闭");
                if matches(&event) {
                    break event;
                }
            }
        })
        .await
        .expect("等待事件超时")
    }

    async fn settle(&mut self) -> AppEvent {
        self.next_event(|event| matches!(event, AppEvent::SessionControlSettled { .. }))
            .await
    }

    /// 提交一条普通消息，返回输入是否被保留待确认。
    fn submit_message(&mut self, text: &str) -> bool {
        self.app.prompt.insert_str_raw(text);
        moc_tui::queue::submit(&mut self.app, &self.connection, false);
        !self.app.prompt_running
            && !self.app.inflight_prompts.contains(&self.session)
            && self.app.prompt.text == text
    }

    async fn transcript_contains(&self, needle: &str) -> bool {
        let loaded = self
            .connection
            .client
            .call::<SessionLoad>(SessionLoadParams {
                omit_auxiliary: false,
                session_id: self.session.clone(),
                max_entries: None,
                read_only: false,
            })
            .await
            .unwrap();
        loaded.entries.iter().any(|entry| {
            entry
                .context_message()
                .is_some_and(|message| message.text().contains(needle))
        })
    }

    async fn shutdown(self) {
        self.connection.shutdown().await;
        self.core.shutdown().await;
    }
}

#[tokio::test]
async fn export_command_writes_markdown_and_reports_existing_path_without_overwrite() {
    let (_core, connection, mut app, mut receiver, root) = app_with_core().await;
    for (command, success) in [
        ("/export 会话.md", true),
        ("/export 会话.md", false),
        ("/export", true),
    ] {
        execute_command(&mut app, &connection, command.into());
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(event @ AppEvent::CommandNote { .. }) = receiver.recv().await {
                    break event;
                }
            }
        })
        .await
        .unwrap();
        let AppEvent::CommandNote { result, .. } = event else {
            unreachable!()
        };
        assert_eq!(result.is_ok(), success);
        if let Ok(note) = result {
            assert!(note.contains(root.path().to_str().unwrap()));
        }
    }
    let content = std::fs::read_to_string(root.path().join("会话.md")).unwrap();
    assert!(content.contains("test/model"));
    assert!(content.contains("暂无对话历史"));
}

#[tokio::test]
async fn compact_empty_session_settles_with_friendly_notice_without_model_calls() {
    let mut h = SlowCompactionHarness::new().await;
    let session = h
        .connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap();
    h.session = session.id.clone();
    h.app.session = Some(session);
    let before = h.upstream.received_requests().await.unwrap().len();
    execute_command(&mut h.app, &h.connection, "/compact".into());
    let event = h.settle().await;
    assert!(
        matches!(&event, AppEvent::SessionControlSettled { result: Ok(_), notice: Some(notice), .. } if notice == "暂无可压缩的对话历史")
    );
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert_eq!(h.app.notice.as_deref(), Some("暂无可压缩的对话历史"));
    assert!(!h.app.inflight_session_ops.contains(&h.session));
    assert_eq!(h.upstream.received_requests().await.unwrap().len(), before);
    execute_command(&mut h.app, &h.connection, "/shake media".into());
    let event = h.settle().await;
    assert!(
        matches!(&event, AppEvent::SessionControlSettled { result: Ok(_), notice: Some(notice), .. } if notice == "上下文中没有需要移除的媒体")
    );
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert!(!h.app.inflight_session_ops.contains(&h.session));
    assert_eq!(h.upstream.received_requests().await.unwrap().len(), before);
    h.shutdown().await;
}

/// `/usage` 与状态栏后台刷新走同一条 core 统计：回执带请求序号，
/// `show` 决定是否把明细写进转写。
#[tokio::test]
async fn usage_refresh_reads_session_totals_from_core() {
    let (_core, connection, mut app, mut receiver, _root) = app_with_core().await;

    execute_command(&mut app, &connection, "/usage".into());
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv())
        .await
        .expect("用量回执应在超时前返回")
        .expect("事件队列未关闭");
    let AppEvent::Usage {
        request,
        result,
        show,
    } = event
    else {
        panic!("应收到用量事件");
    };
    assert!(show, "/usage 要把明细写进转写");
    assert_eq!(request, 1, "回执带回发起时的请求序号");
    assert_eq!(result.total.calls, 0, "新会话还没有模型调用");
    app.apply_session_usage(request, result);
    assert_eq!(app.session_tokens(), (0, 0));

    // 提示收尾后的后台刷新同样取统计，但不写转写。
    let blocks = app.blocks.len();
    refresh_usage(&mut app, &connection, false);
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv())
        .await
        .expect("后台用量回执应在超时前返回")
        .expect("事件队列未关闭");
    let AppEvent::Usage {
        request,
        result,
        show,
    } = event
    else {
        panic!("应收到用量事件");
    };
    assert!(!show, "后台刷新静默");
    assert!(request > 1);
    app.apply_session_usage(request, result);
    assert_eq!(app.blocks.len(), blocks, "静默刷新不写转写");
}

/// 点状态栏右侧统计段 = 输入 `/usage`：命中区正好盖住渲染的统计文本，
/// 点击发出带 `show` 的刷新请求（明细写进转写）。
#[tokio::test]
async fn statusline_usage_click_runs_usage_command() {
    use moc_protocol::{ModelUsageSummary, SessionUsageResult};

    let (core, connection, mut app, mut receiver, _root) = app_with_core().await;
    let summary = || ModelUsageSummary {
        model: "p/m".into(),
        source: moc_protocol::methods::UsageSource::Session,
        calls: 1,
        failed_calls: 0,
        unknown_calls: 0,
        input_tokens: 1_200,
        output_tokens: 340,
        cached_input_tokens: None,
        cache_creation_input_tokens: None,
        reasoning_tokens: None,
        active_ms: 1_000,
        ttft_ms: 0,
        ttft_calls: 0,
        gen_ms: 0,
        pricing: None,
    };
    let request = app.begin_usage_request();
    app.apply_session_usage(
        request,
        SessionUsageResult {
            models: Vec::new(),
            total: summary(),
            tool_ms: 0,
            swarm: None,
        },
    );

    let terminal = draw_frame(&mut app, 100, 24);
    let area = app.usage_area;
    assert!(!area.is_empty(), "有用量时统计段应登记命中区");
    let text: String = (area.x..area.x.saturating_add(area.width))
        .filter_map(|x| terminal.backend().buffer().cell((x, area.y)))
        .map(|cell| cell.symbol())
        .collect();
    assert!(text.contains('⇅'), "命中区应正好盖住统计段：{text:?}");

    handle_mouse_with_connection(&mut app, &connection, left_click(area.x, area.y));
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv())
        .await
        .expect("点击应触发用量回执")
        .expect("事件队列未关闭");
    let AppEvent::Usage { show, .. } = event else {
        panic!("应收到用量事件");
    };
    assert!(show, "点击统计段等价 /usage：明细要写进转写");

    connection.shutdown().await;
    core.shutdown().await;
}

/// 插件命令参与补全与分派：`/plugins` 读回清单，插件命令的结果写进转写。
#[tokio::test]
async fn plugin_commands_complete_and_run_through_core() {
    let (core, connection, mut app, mut receiver, root) = app_with_core().await;
    let dir = root.path().join(".moc/plugins/demo");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("plugin.json"), r#"{"name":"demo"}"#).unwrap();
    std::fs::write(
        dir.join("index.js"),
        r#"
        export default {
          commands: { demo: { description: "示例命令", run: args => `cmd:${args}` } }
        };
        "#,
    )
    .unwrap();

    execute_command(&mut app, &connection, "/plugins".into());
    let mut plugins = None;
    let mut listing = None;
    while plugins.is_none() || listing.is_none() {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv())
            .await
            .expect("插件清单应在超时前返回")
            .expect("事件队列未关闭");
        match event {
            AppEvent::Plugins(list) => plugins = Some(list),
            AppEvent::PluginOutput { text, error, .. } => {
                assert!(!error, "{text}");
                listing = Some(text);
            }
            _ => {}
        }
    }
    let plugins = plugins.expect("收到清单");
    // 主循环收到清单时会同步命令注册表；这里手动同步一次，不重复跑整个事件循环。
    app.commands.set_plugins(&plugins);
    app.plugins = plugins.clone();
    assert_eq!(plugins[0].name, "demo");
    assert_eq!(plugins[0].commands[0].name, "demo");
    assert!(
        listing.expect("列出插件").contains("command /demo"),
        "清单里要列出插件命令"
    );
    // 清单顺带刷新补全表；插件命令与内置命令一起参与前缀匹配。
    app.prompt.insert_str_raw("/demo");
    let completion =
        moc_tui::widgets::completion::CompletionState::derive(&app).expect("插件命令可补全");
    assert_eq!(completion.candidates[0].value, "/demo");

    app.blocks.clear();
    execute_command(&mut app, &connection, "/demo 参数".into());
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv())
            .await
            .expect("命令结果应在超时前返回")
            .expect("事件队列未关闭");
        if let AppEvent::PluginOutput { name, text, error } = event {
            assert_eq!(name, "demo");
            assert!(!error, "{text}");
            assert_eq!(text, "cmd:参数");
            break;
        }
    }

    connection.shutdown().await;
    core.shutdown().await;
}

#[tokio::test]
async fn alt_m_cycles_the_session_engine() {
    moc_i18n::set_locale("zh");

    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "language='zh'\n[models.roles]\ndefault='test/model'\n[providers.test]\napi='openai_chat'\nbase_url='http://127.0.0.1:9/v1'\n[providers.test.models.model]\n[context_files]\nenabled=false\n[skills]\nenabled=false\n[sandbox]\ndefault_mode='full'\n",
    )
    .unwrap();
    let core = Core::new(CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    })
    .unwrap();
    let (events, _receiver) = unbounded_channel();
    let connection = connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let mut app = App::new(Theme::global(), events);
    let session = connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap();
    let session_id = session.id.clone();
    app.session = Some(session);

    handle_key(&mut app, &connection, KeyModifiers::ALT, KeyCode::Char('m'));

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let session = connection
                .client
                .call::<SessionLoad>(SessionLoadParams {
                    omit_auxiliary: false,
                    session_id: session_id.clone(),
                    max_entries: None,
                    read_only: false,
                })
                .await
                .unwrap()
                .session;
            if session.engine == SessionEngine::Ptc {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("Alt+M 应切换到 PTC 引擎");

    connection.shutdown().await;
    core.shutdown().await;
}

/// 点图例弹出就地菜单：悬停高亮、点条目切换引擎、再点图例关闭，键位同样可用。
#[tokio::test]
async fn engine_menu_switches_the_session_engine() {
    moc_i18n::set_locale("zh");

    async fn wait_for_engine(
        connection: &EmbeddedConnection,
        session_id: &str,
        expected: SessionEngine,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let session = connection
                    .client
                    .call::<SessionLoad>(SessionLoadParams {
                        omit_auxiliary: false,
                        session_id: session_id.to_owned(),
                        max_entries: None,
                        read_only: false,
                    })
                    .await
                    .unwrap()
                    .session;
                if session.engine == expected {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("引擎应切换为期望值");
    }

    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("config.toml"),
        "language='zh'\n[models.roles]\ndefault='test/model'\n[providers.test]\napi='openai_chat'\nbase_url='http://127.0.0.1:9/v1'\n[providers.test.models.model]\n[context_files]\nenabled=false\n[skills]\nenabled=false\n[sandbox]\ndefault_mode='full'\n",
    )
    .unwrap();
    let core = Core::new(CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    })
    .unwrap();
    let (events, _receiver) = unbounded_channel();
    let connection = connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let mut app = App::new(Theme::global(), events);
    let session = connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap();
    let session_id = session.id.clone();
    app.session = Some(session);

    // 图例命中区与菜单区域由绘制回填；这里摆出与渲染一致的坐标。
    app.engine_area = ratatui::layout::Rect::new(60, 20, 4, 1);
    let menu_area = ratatui::layout::Rect::new(44, 14, 24, 5);
    let mouse = |kind: MouseEventKind, column: u16, row: u16| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    // 点图例开菜单：默认高亮当前模式。
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::Down(MouseButton::Left), 61, 20),
    );
    assert!(app.engine_menu.is_some(), "点模式图例应弹出菜单");
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(0));

    // 悬停在条目上即高亮该条，移出菜单不改选择。
    app.engine_menu.as_mut().unwrap().area = menu_area;
    handle_mouse_with_connection(&mut app, &connection, mouse(MouseEventKind::Moved, 45, 17));
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(2));
    handle_mouse_with_connection(&mut app, &connection, mouse(MouseEventKind::Moved, 10, 5));
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(2));

    // 菜单内滚轮与 ↑↓ 同语义循环换高亮；菜单外照旧穿透、菜单不关。
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::ScrollDown, 45, 16),
    );
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(0));
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::ScrollUp, 45, 16),
    );
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(2));
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::ScrollDown, 10, 5),
    );
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(2));
    assert!(app.engine_menu.is_some(), "菜单外滚轮不关菜单");

    // 点第二条（ptc）直达该引擎。
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::Down(MouseButton::Left), 45, 16),
    );
    assert!(app.engine_menu.is_none(), "选中条目后菜单关闭");
    wait_for_engine(&connection, &session_id, SessionEngine::Ptc).await;
    // core 通过 `EngineChanged` 推送新引擎，事件循环据此更新本地会话；此处手动对齐。
    app.session.as_mut().unwrap().engine = SessionEngine::Ptc;

    // 再点图例开菜单，再点一次图例应关闭而不是重开。
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::Down(MouseButton::Left), 61, 20),
    );
    assert!(app.engine_menu.is_some());
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(1));
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::Down(MouseButton::Left), 61, 20),
    );
    assert!(app.engine_menu.is_none(), "再次点图例关闭菜单");

    // 键盘路径：开菜单后 ↓ 选到 clm，Enter 应用。
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::Down(MouseButton::Left), 61, 20),
    );
    handle_key(&mut app, &connection, KeyModifiers::NONE, KeyCode::Down);
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(2));
    handle_key(&mut app, &connection, KeyModifiers::NONE, KeyCode::Enter);
    assert!(app.engine_menu.is_none());
    wait_for_engine(&connection, &session_id, SessionEngine::ClmExperimental).await;

    // 普通输入先关掉菜单再照常处理：菜单不会吞键。
    app.session.as_mut().unwrap().engine = SessionEngine::Ptc;
    handle_mouse_with_connection(
        &mut app,
        &connection,
        mouse(MouseEventKind::Down(MouseButton::Left), 61, 20),
    );
    assert_eq!(app.engine_menu.as_ref().map(|menu| menu.selected), Some(1));
    let revision = app.prompt_revision;
    handle_key(
        &mut app,
        &connection,
        KeyModifiers::NONE,
        KeyCode::Char('h'),
    );
    assert!(app.engine_menu.is_none(), "输入字符只关菜单");
    assert_eq!(app.prompt.text, "h", "字符照常进入输入框");
    assert_ne!(app.prompt_revision, revision);

    connection.shutdown().await;
    core.shutdown().await;
}

/// `/context` 打开统一总览，并装入 core 的真实快照。
#[tokio::test]
async fn context_command_opens_content_window_with_core_sections() {
    use moc_protocol::methods::ContextContentResult;

    let (core, connection, mut app, mut receiver, _root) = app_with_core().await;
    execute_command(&mut app, &connection, "/context".into());
    assert!(
        matches!(app.modal, Some(Modal::ContextContent { .. })),
        "/context 打开统一上下文面板"
    );

    let event = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv())
        .await
        .expect("正文分块应在超时前返回")
        .expect("事件队列未关闭");
    let AppEvent::ContextContent {
        request,
        session_id,
        result,
    } = event
    else {
        panic!("应收到上下文正文事件");
    };
    assert_eq!(app.session.as_ref().unwrap().id, session_id);
    let content = result.expect("读取上下文正文");

    apply_context_content(&mut app, request, Ok(content));
    let Some(Modal::ContextContent { .. }) = app.modal.as_ref() else {
        panic!("正文窗应保持打开");
    };

    // 窗已关掉时回执不得把窗重新打开。
    app.modal = None;
    apply_context_content(
        &mut app,
        request,
        Ok(ContextContentResult {
            context_window: 1,
            total_tokens: 1,
            sections: Vec::new(),
            ..Default::default()
        }),
    );
    assert!(app.modal.is_none());
    core.shutdown().await;
}

#[tokio::test]
async fn input_bang_commands_render_results_and_remain_out_of_agent_context_when_private() {
    moc_i18n::set_locale("zh");
    use moc_tui::transcript::Block;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("config.toml"), "language='zh'\n[models.roles]\ndefault='test/model'\n[providers.test]\napi='openai_chat'\nbase_url='http://127.0.0.1:1/v1'\n[providers.test.models.model]\n[context_files]\nenabled=false\n[skills]\nenabled=false\n[sandbox]\ndefault_mode='full'\n").unwrap();
    let core = Core::new(CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    })
    .unwrap();
    let (events, mut receiver) = unbounded_channel();
    let mut connection = connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let session = connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap();
    let id = session.id.clone();
    let attached = attach_session(&connection.client, &id, false)
        .await
        .unwrap();
    let moc_protocol::SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("应返回内联快照")
    };
    let mut app = App::new(Theme::global(), events);
    app.session = Some(session);
    moc_tui::queue::attached(
        &mut app,
        &connection,
        &id,
        snapshot.queue,
        snapshot.main_operation_id,
    );
    app.tool_detail = DetailLevel::Full;
    // 长粘贴经 chip 展开，再作为多行 Bash 脚本执行。
    app.prompt.insert_str_raw("!");
    app.prompt.insert_text("printf 'TUI_PUBLIC\\n'\nprintf 'TUI_SECOND\\n'\nprintf 'TUI_THIRD\\n'\nprintf 'TUI_FOURTH\\n'\nuntil test -f tui-release; do sleep 0.02; done");
    assert!(app.prompt.text.contains("[paste#"));
    commit_prompt(&mut app, &connection);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        // 第一条命令保持运行，直到第二条命令已在 Core 入队。
        loop {
            let UiUpdate::Session(update) = connection.updates.recv().await.unwrap();
            let started = matches!(update.update, SessionUpdate::BashStarted { .. });
            apply_update_and_refresh(&mut app, &connection, id.clone(), update.update);
            if started {
                break;
            }
        }
        app.prompt
            .insert_text("!!printf TUI_PRIVATE\nprintf done > tui-marker\n:\n:");
        commit_prompt(&mut app, &connection);
        assert!(app.queue_views[&id].saving, "运行中的命令必须排队");
        while app.queue_views[&id].saving {
            if let event @ AppEvent::Queue(_) = receiver.recv().await.unwrap() {
                moc_tui::interaction::handle_event(&mut app, &connection, event);
            }
        }
        assert_eq!(app.queues[&id].len(), 1, "排队回执：{:?}", app.notice);
        assert!(app.queue_views[&id].snapshot.items[0].shell);
        std::fs::write(root.path().join("tui-release"), "").unwrap();

        // 只有直接提交的命令返回 RPC 回执，排队命令由 Core 驱动。
        let mut returned = false;
        let mut completed = 0;
        while !returned || completed < 2 || app.queue_views[&id].operation.is_some() {
            tokio::select! {
                Some(UiUpdate::Session(update)) = connection.updates.recv() => {
                    if matches!(update.update, SessionUpdate::ToolFinished { .. }) {
                        completed += 1;
                    }
                    apply_update_and_refresh(&mut app, &connection, id.clone(), update.update);
                }
                Some(event) = receiver.recv() => {
                    if let AppEvent::PromptReturned { result, .. } = &event {
                        result.as_ref().unwrap();
                        returned = true;
                    } else if !matches!(event, AppEvent::Queue(_)) {
                        continue;
                    }
                    moc_tui::interaction::handle_event(&mut app, &connection, event);
                }
            }
        }
        assert!(app.queues[&id].is_empty());
    })
    .await
    .unwrap();
    assert!(!app.prompt_running);
    assert_eq!(
        std::fs::read_to_string(root.path().join("tui-marker")).unwrap(),
        "done"
    );
    assert!(app.blocks.iter().any(|entry| matches!(&entry.block, Block::Tool(tool) if tool.result.as_deref().is_some_and(|result| result.contains("TUI_FOURTH")))));
    assert!(app.blocks.iter().any(|entry| matches!(&entry.block, Block::Tool(tool) if tool.result.as_deref() == Some("TUI_PRIVATE"))));
    assert!(
        !app.blocks
            .iter()
            .any(|entry| matches!(entry.block, Block::User { .. } | Block::Assistant { .. }))
    );
    let loaded = connection
        .client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: id,
            max_entries: None,
            read_only: false,
        })
        .await
        .unwrap();
    assert!(loaded.entries.iter().any(|entry| {
        entry
            .context_message()
            .is_some_and(|message| message.text().contains("TUI_PUBLIC"))
    }));
    assert!(
        !loaded
            .entries
            .iter()
            .filter_map(|entry| entry.context_message())
            .any(|message| message.text().contains("TUI_PRIVATE"))
    );
    app.blocks = moc_tui::transcript_restore::blocks_from_entries(&loaded.entries);
    app.view_gen += 1;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 34)).unwrap();
    let mut view = render::ScrollbackView::new();
    terminal
        .draw(|frame| render::draw(frame, &mut app, &mut view))
        .unwrap();
    let surface = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(surface.contains("! bash"));
    assert!(surface.contains("!! bash"));
    assert!(surface.contains("TUI_PUBLIC"));
    assert!(surface.contains("TUI_PRIVATE"));
    connection.shutdown().await;
    core.shutdown().await;
}

/// 模型选择器回报容量缺口时渲染压缩确认卡片，确认后先切换再由新模型压缩。
#[tokio::test]
async fn model_picker_asks_before_compacting() {
    moc_i18n::set_locale("zh");
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    let upstream = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(|request: &wiremock::Request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("请求 JSON");
            if body["stream"] == true {
                ResponseTemplate::new(200).set_body_raw(
                    "data: {\"id\":\"reply\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"答复\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    "text/event-stream",
                )
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": "summary",
                    "choices": [{
                        "index": 0,
                        "message": {"role": "assistant", "content": "检查点"},
                        "finish_reason": "stop"
                    }]
                }))
            }
        })
        .mount(&upstream)
        .await;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("config.toml"), format!(
        "language='zh'\n[models.roles]\ndefault='test/model:off'\n[providers.test]\napi='openai_chat'\nbase_url='{}'\n[providers.test.models.model]\ncontext_window=100000\n[providers.test.models.tiny]\ncontext_window=32000\nmax_output_tokens=4096\n[compaction]\nmethod='moc'\n[context_files]\nenabled=false\n[skills]\nenabled=false\n[sandbox]\ndefault_mode='full'\n",
        upstream.uri(),
    )).unwrap();
    let core = Core::new(CoreConfig {
        home: root.path().to_owned(),
        cwd: root.path().to_owned(),
        user_home: Some(root.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: Some(root.path().join("sessions")),
        client: Default::default(),
        ptc_worker: None,
    })
    .unwrap();
    let (events, mut receiver) = unbounded_channel();
    let mut connection = connect_embedded(core.clone(), events.clone())
        .await
        .unwrap();
    let mut app = App::new(Theme::global(), events);
    let session = connection
        .client
        .call::<SessionNew>(SessionNewParams {
            permission: None,
            policy_version: None,
            cwd: None,
            model: None,
            title: None,
            engine: SessionEngine::Standard,
            plan_active: false,
            grill: Default::default(),
            fast_mode: false,
            worktree: None,
        })
        .await
        .unwrap();
    let id = session.id.clone();
    attach_session(&connection.client, &id, false)
        .await
        .unwrap();
    app.session = Some(session);
    app.models = connection
        .client
        .call::<ConfigGet>(ConfigGetParams {})
        .await
        .unwrap()
        .models;
    // 历史超过目标窗口，但系统前缀和摘要请求仍能放下。
    connection
        .client
        .call::<SessionPrompt>(PromptParams {
            session_id: id,
            input: vec![InputPart::Text {
                text: "上下文填充".repeat(8000),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        })
        .await
        .unwrap();

    app.open_model_picker();
    let Some(Modal::Model {
        entries, picker, ..
    }) = app.modal.as_mut()
    else {
        panic!("模型选择器应打开");
    };
    // 候选首位是 Fusion 特殊项：按 selector 找 tiny 的条目下标。
    picker.selected = entries
        .iter()
        .position(|entry| entry.selector == "test/tiny")
        .expect("候选里有 tiny");
    handle_modal_key(&mut app, &connection, KeyModifiers::NONE, KeyCode::Enter);

    let event = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(event @ AppEvent::ModelSwitchConfirm { .. }) = receiver.recv().await {
                break event;
            }
        }
    })
    .await
    .expect("选择模型后应回报容量缺口");
    let AppEvent::ModelSwitchConfirm {
        selector, overflow, ..
    } = &event
    else {
        unreachable!("循环只返回确认事件");
    };
    assert_eq!(overflow.context_window, 32000);
    assert!(overflow.tokens > overflow.context_window, "{overflow:?}");
    assert_eq!(selector.strip_suffix(":off").unwrap_or(selector), "test/tiny");
    let warning = format!("超过{selector}的窗口上限");
    moc_tui::interaction::handle_event(&mut app, &connection, event);
    assert!(
        matches!(app.modal, Some(Modal::SwitchModel { option: 0, .. })),
        "确认卡片应打开并默认停在切换项"
    );

    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 32)).unwrap();
    let mut view = render::ScrollbackView::new();
    terminal
        .draw(|frame| render::draw(frame, &mut app, &mut view))
        .unwrap();
    let surface = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    // 宽字符在缓冲区里占两个单元，拼接后每个汉字后面留一个占位空格。
    let compact: String = surface.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(compact.contains(&warning), "{compact}");

    handle_modal_key(&mut app, &connection, KeyModifiers::NONE, KeyCode::Enter);
    let event = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(event @ AppEvent::SessionControlSettled { .. }) = receiver.recv().await {
                break event;
            }
        }
    })
    .await
    .expect("确认后应回报切换结果");
    let AppEvent::SessionControlSettled { result, .. } = &event else {
        unreachable!("循环只返回收尾事件");
    };
    assert_eq!(result.as_ref().ok().cloned().flatten(), None, "{result:?}");
    moc_tui::interaction::handle_event(&mut app, &connection, event);
    assert!(app.modal.is_none(), "切换完成应关闭确认卡片");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while app.session.as_ref().unwrap().model != "test/tiny:off" {
            let UiUpdate::Session(update) = connection.updates.recv().await.unwrap();
            apply_update(&mut app, update.update);
        }
    })
    .await
    .expect("模型变化通知应写回会话模型");
    connection.shutdown().await;
    core.shutdown().await;
}

/// 切换模型的压缩不是提示，不产生队列授权；保留输入，确认后打到新模型。
#[tokio::test]
async fn model_switch_confirmation_keeps_input_until_explicit_submit() {
    let mut h = SlowCompactionHarness::new().await;
    h.app.open_model_picker();
    let Some(Modal::Model {
        entries, picker, ..
    }) = h.app.modal.as_mut()
    else {
        panic!("模型选择器应打开");
    };
    // 候选首位是 Fusion 特殊项：按 selector 找 tiny 的条目下标。
    picker.selected = entries
        .iter()
        .position(|entry| entry.selector == "test/tiny")
        .expect("候选里有 tiny");
    handle_modal_key(
        &mut h.app,
        &h.connection,
        KeyModifiers::NONE,
        KeyCode::Enter,
    );

    let event = h
        .next_event(|event| matches!(event, AppEvent::ModelSwitchConfirm { .. }))
        .await;
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert!(matches!(
        h.app.modal,
        Some(Modal::SwitchModel { option: 0, .. })
    ));
    handle_modal_key(
        &mut h.app,
        &h.connection,
        KeyModifiers::NONE,
        KeyCode::Enter,
    );
    assert!(
        h.app.inflight_session_ops.contains(&h.session),
        "切换压缩在飞时应标记会话忙"
    );

    // 关掉卡片不会把压缩当作成功完成用户任务。
    handle_modal_key(&mut h.app, &h.connection, KeyModifiers::NONE, KeyCode::Esc);
    assert!(h.app.modal.is_none(), "Esc 关闭确认卡片");
    assert!(h.submit_message("压缩期间的消息"), "压缩在飞时应保留输入");
    assert!(
        !h.transcript_contains("压缩期间的消息").await,
        "压缩结束前不应发送该消息"
    );

    h.gate.open();
    let event = h.settle().await;
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert!(
        h.app
            .queues
            .get(&h.session)
            .is_none_or(|queue| queue.is_empty()),
        "压缩不能成为待发队列的前置任务"
    );
    assert_eq!(h.app.prompt.text, "压缩期间的消息");
    assert!(!h.app.prompt_running && !h.transcript_contains("压缩期间的消息").await);
    moc_tui::queue::submit(&mut h.app, &h.connection, false);
    assert!(h.app.prompt_running && h.app.inflight_prompts.contains(&h.session));
    let event = h
        .next_event(|event| matches!(event, AppEvent::PromptReturned { .. }))
        .await;
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert!(!h.app.prompt_running);
    assert!(h.transcript_contains("压缩期间的消息").await);

    let requests = h.upstream.received_requests().await.unwrap();
    assert!(
        requests.iter().any(|request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            body["model"] == "tiny"
                && body["stream"] == true
                && body.to_string().contains("压缩期间的消息")
        }),
        "确认发送后应使用切换后的模型"
    );
    h.shutdown().await;
}

/// 手动压缩不触发提示队列，压缩完成后由用户确认发送。
#[tokio::test]
async fn manual_compaction_keeps_input_without_unlocking_queue() {
    let mut h = SlowCompactionHarness::new().await;
    execute_command(&mut h.app, &h.connection, "/compact".into());
    assert!(
        h.app.inflight_session_ops.contains(&h.session),
        "手动压缩在飞时应标记会话忙"
    );
    assert!(
        h.submit_message("压缩期间的消息"),
        "手动压缩在飞时应保留输入"
    );

    h.gate.open();
    let event = h.settle().await;
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert_eq!(h.app.notice.as_deref(), Some("上下文压缩已完成。"));
    assert_eq!(h.app.prompt.text, "压缩期间的消息");
    assert!(!h.app.prompt_running && !h.transcript_contains("压缩期间的消息").await);
    moc_tui::queue::submit(&mut h.app, &h.connection, false);
    assert!(h.app.prompt_running && h.app.inflight_prompts.contains(&h.session));
    let event = h
        .next_event(|event| matches!(event, AppEvent::PromptReturned { .. }))
        .await;
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert!(h.transcript_contains("压缩期间的消息").await);
    h.shutdown().await;
}

#[tokio::test]
async fn authentication_failure_does_not_leave_tui_prompt_running() {
    use wiremock::{Mock, ResponseTemplate, matchers::method};
    let mut h = SlowCompactionHarness::new().await;
    h.upstream.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"message": "Invalid API key"}
        })))
        .mount(&h.upstream)
        .await;
    assert!(!h.submit_message("认证失败"));
    let event = h
        .next_event(|event| matches!(event, AppEvent::PromptReturned { .. }))
        .await;
    if let AppEvent::PromptReturned { result, .. } = &event {
        assert!(
            result
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("Invalid API key")
        );
    }
    while let Ok(update) = h.connection.updates.try_recv() {
        let UiUpdate::Session(update) = update;
        apply_update(&mut h.app, update.update);
    }
    moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    assert!(!h.app.prompt_running);
    assert!(!h.app.inflight_prompts.contains(&h.session));
    assert!(h.app.prompt_started_at.is_none());
    h.connection.shutdown().await;
    h.core.shutdown().await;
}

#[tokio::test]
async fn personal_picker_uses_private_channel_and_never_starts_unconfigured_browser() {
    let mut h = SlowCompactionHarness::new().await;
    moc_tui::test_support::personal_open(&mut h.app, &h.connection);
    assert_eq!(h.app.personal.rows[0].1["type"], "list");
    moc_tui::test_support::personal_key(&mut h.app, KeyCode::Enter);
    let event = h
        .next_event(|e| matches!(e, AppEvent::Personal(_, _)))
        .await;
    let AppEvent::Personal(tx, reply) = event else {
        unreachable!()
    };
    assert_eq!(reply["type"], "error");
    assert!(reply.get("tabs").is_none());
    assert!(
        h.core
            .browser_manager()
            .get_session(&h.session)
            .await
            .is_none()
    );
    let receive = |app: &mut App, value| {
        moc_tui::test_support::personal_receive(app, &h.connection, tx.clone(), value)
    };
    receive(
        &mut h.app,
        serde_json::json!({"type":"source","write":false,"title":"fixture"}),
    );
    assert_eq!(
        h.app.personal.rows[2].1,
        serde_json::json!({"type":"grant","write":true})
    );
    receive(
        &mut h.app,
        serde_json::json!({"type":"source","write":true,"title":"fixture"}),
    );
    assert_eq!(
        h.app.personal.rows[2].1,
        serde_json::json!({"type":"grant","write":false})
    );
    receive(
        &mut h.app,
        serde_json::json!({"type":"picking","round":"active"}),
    );
    for round in ["obsolete", "active", "active"] {
        receive(
            &mut h.app,
            serde_json::json!({"type":"picked","round":round,"items":[{"name":"first","ref":"p1"},{"name":"second","ref":"p2"}]}),
        );
    }
    assert_eq!(h.app.personal.rows.len(), 6);
    assert!(h.app.personal.rows[4].0.ends_with("first"));
    assert!(h.app.personal.rows[5].0.ends_with("second"));
    receive(&mut h.app, serde_json::json!({"type":"ended"}));
    assert!(!h.app.personal.pending());
    h.shutdown().await;
}

#[tokio::test]
async fn compact_queues_enter_and_dispatches_only_after_success() {
    let mut h = SlowCompactionHarness::new().await;
    attach_queue(&mut h).await;
    execute_command(&mut h.app, &h.connection, "/compact".into());
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while h.app.compaction_progress.is_none() {
            let UiUpdate::Session(update) = h.connection.updates.recv().await.unwrap();
            apply_update_and_refresh(&mut h.app, &h.connection, h.session.clone(), update.update);
        }
    })
    .await
    .expect("未收到压缩开始事件");
    assert!(!h.submit_message("压缩后发送"));
    receipt(&mut h).await;
    assert!(!h.transcript_contains("压缩后发送").await);
    wait_for_message(&mut h, "压缩后发送").await;
    h.shutdown().await;
}

async fn attach_queue(h: &mut SlowCompactionHarness) {
    let attached = attach_session(&h.connection.client, &h.session, false)
        .await
        .unwrap();
    let moc_protocol::SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot else {
        panic!("应返回内联快照")
    };
    moc_tui::queue::attached(
        &mut h.app,
        &h.connection,
        &h.session,
        snapshot.queue,
        snapshot.main_operation_id,
    );
}

// 等到真实的 PromptStarted：既有可定向的主槽，也已经提交了原用户输入。
async fn running() -> SlowCompactionHarness {
    let mut h = SlowCompactionHarness::new().await;
    attach_queue(&mut h).await;
    h.submit_message("阻塞第一轮");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let UiUpdate::Session(update) = h.connection.updates.recv().await.unwrap();
            let started = matches!(update.update, SessionUpdate::PromptStarted { .. });
            apply_update_and_refresh(&mut h.app, &h.connection, h.session.clone(), update.update);
            if started {
                break;
            }
        }
    })
    .await
    .expect("未收到主操作启动事件");
    assert!(h.app.queue_views[&h.session].operation.is_some());
    h
}

async fn receipt(h: &mut SlowCompactionHarness) {
    assert!(h.app.queue_views[&h.session].saving, "应先暂存请求");
    while h.app.queue_views[&h.session].saving {
        let event = h
            .next_event(|event| matches!(event, AppEvent::Queue(_)))
            .await;
        moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    }
    assert_eq!(
        h.app.queue_views[&h.session].snapshot.items.len(),
        1,
        "{:?}",
        h.app.notice
    );
}

async fn wait_for_message(h: &mut SlowCompactionHarness, text: &str) {
    h.gate.open();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let UiUpdate::Session(update) = h.connection.updates.recv().await.unwrap();
            let done = matches!(
                update.update,
                SessionUpdate::MainSlotChanged { operation_id: None }
            );
            apply_update_and_refresh(&mut h.app, &h.connection, h.session.clone(), update.update);
            if done {
                break;
            }
        }
    })
    .await
    .expect("等待队列排空");
    let page = h
        .connection
        .client
        .call::<SessionLoad>(SessionLoadParams {
            omit_auxiliary: false,
            session_id: h.session.clone(),
            max_entries: None,
            read_only: false,
        })
        .await
        .unwrap();
    assert_eq!(
        page.entries
            .iter()
            .filter(|e| e.message.text() == text)
            .count(),
        1,
        "用户消息只落库一次"
    );
    assert_eq!(
        h.app
            .blocks
            .iter()
            .filter(|e| matches!(&e.block, moc_tui::transcript::Block::User { text: body } if body == text))
            .count(),
        1,
        "用户消息只回显一次"
    );
    assert!(h.app.queue_views[&h.session].snapshot.items.is_empty());
}

#[tokio::test]
async fn core_drains_queue_while_modal_is_open() {
    let mut h = running().await;
    h.app.prompt.insert_str_raw("弹窗打开时继续执行");
    moc_tui::queue::submit(&mut h.app, &h.connection, true);
    receipt(&mut h).await;
    h.app.modal = Some(Modal::Help { scroll: 0 });
    wait_for_message(&mut h, "弹窗打开时继续执行").await;
    assert!(h.app.modal.is_some());
    handle_modal_key(&mut h.app, &h.connection, KeyModifiers::NONE, KeyCode::Esc);
    assert!(h.app.modal.is_none());
    h.shutdown().await;
}

#[tokio::test]
async fn ask_command_queues_a_read_only_prompt() {
    let mut h = running().await;
    // 收尾时生成指示器可以先熄灭，不能据此改走直接发送。
    h.app.prompt_running = false;
    h.app.inflight_prompts.clear();
    execute_command(&mut h.app, &h.connection, "/ask !echo example".into());
    receipt(&mut h).await;
    assert_eq!(
        h.app.session.as_ref().unwrap().engine,
        SessionEngine::Standard
    );
    execute_command(&mut h.app, &h.connection, "/ask".into());
    assert_eq!(h.app.notice.as_deref(), Some("用法：/ask <question>"));
    assert_eq!(h.app.queues[&h.session].len(), 1);
    let item = &h.app.queues[&h.session][0];
    assert_eq!(item.mode, Some(moc_protocol::PromptMode::Ask));
    let id = item.id;
    h.app.prompt.insert_str_raw("已有草稿");
    moc_tui::queue::edit(&mut h.app, &h.connection, id);
    assert_eq!(h.app.prompt.text, "已有草稿");
    assert!(!h.app.queue_views[&h.session].saving);
    h.app.prompt.take_draft();
    moc_tui::queue::edit(&mut h.app, &h.connection, id);
    while h.app.queue_views[&h.session].saving {
        let event = h.next_event(|e| matches!(e, AppEvent::Queue(_))).await;
        moc_tui::interaction::handle_event(&mut h.app, &h.connection, event);
    }
    assert_eq!(h.app.prompt.text, "!echo example");
    assert!(!h.app.prompt.is_bash_command());
    assert_eq!(h.app.prompt.mode, Some(moc_protocol::PromptMode::Ask));
    moc_tui::queue::submit(&mut h.app, &h.connection, true);
    receipt(&mut h).await;
    wait_for_message(&mut h, "!echo example").await;
    h.shutdown().await;
}

#[tokio::test]
async fn interrupt_submit_targets_the_current_operation() {
    let mut h = running().await;
    h.app.preferences.active_submit = moc_tui::config::ActiveSubmit::Interrupt;
    h.app.prompt.insert_text("中断消息");
    moc_tui::queue::submit(&mut h.app, &h.connection, false);
    receipt(&mut h).await;
    wait_for_message(&mut h, "中断消息").await;
    h.shutdown().await;
}

#[tokio::test]
async fn queue_on_enter_swaps_send_and_queue_keys() {
    let mut h = running().await;
    h.app.preferences.queue_on_enter = true;
    h.app.prompt.insert_text("排队消息");
    moc_tui::queue::submit(&mut h.app, &h.connection, false);
    receipt(&mut h).await;
    assert!(!h.app.cancel_requested && !h.app.steers.contains_key(&h.session));
    h.app.prompt.insert_text("补充消息");
    moc_tui::queue::submit(&mut h.app, &h.connection, true);
    assert_eq!(h.app.queues[&h.session].len(), 1);
    assert_eq!(h.app.steers[&h.session].len(), 1);
    assert_eq!(
        Some(&h.app.steers[&h.session][0].target),
        h.app.queue_views[&h.session].operation.as_ref()
    );
    h.gate.open();
    h.shutdown().await;
}

#[tokio::test]
async fn fork_command_and_rewind_modal_b_key_create_branched_sessions() {
    let (core, connection, mut app, mut receiver, _root) = app_with_core().await;
    let source_id = app.session.as_ref().unwrap().id.clone();

    // 1. `/fork 自定义分支` 应创建并切换到新的分叉会话。
    execute_command(&mut app, &connection, "/fork 自定义分支".to_owned());
    let forked_event = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            match receiver.recv().await {
                Some(event @ AppEvent::Forked { .. }) => break event,
                Some(_) => continue,
                None => panic!("事件通道提前关闭"),
            }
        }
    })
    .await
    .expect("应收到 Forked 事件");
    if let AppEvent::Forked {
        from_rewind_modal,
        result,
    } = forked_event
    {
        assert!(!from_rewind_modal);
        moc_tui::test_support::apply_forked(&mut app, &connection, from_rewind_modal, *result);
    }
    let forked = app.session.as_ref().expect("已切换到分叉会话");
    assert_ne!(forked.id, source_id);
    assert_eq!(forked.forked_from.as_deref(), Some(source_id.as_str()));
    assert_eq!(forked.title, "自定义分支");

    // 2. Rewind 模态选中已回退的未来条目按 `b` 应留在模态并提示拒绝。
    let mut rewind_state = moc_tui::modal::RewindState::default();
    let user_entry = moc_protocol::methods::TranscriptEntry {
        id: "e-future".into(),
        at_ms: 1,
        message: moc_protocol::Message::user_text("测试提问"),
        tool: None,
        bash: None,
        agent: None,
        agent_result: None,
        goal_round: None,
        reminder: None,
        plan_execution: false,
        plan_execution_start: false,
        job_notice: None,
        swarm_wake: None,
        response: None,
        compaction: None,
        degradation: None,
        finish_reason: None,
        failure: None,
        error: None,
    };
    rewind_state.set_entries(vec![], vec![user_entry]);
    app.modal = Some(Modal::Rewind {
        state: rewind_state,
    });
    handle_modal_key(&mut app, &connection, KeyModifiers::NONE, KeyCode::Char('b'));
    let Some(Modal::Rewind { state }) = &app.modal else {
        panic!("future 条目分叉被拒后应留在模态并提示错误");
    };
    assert!(state.error.is_some(), "已回退的未来条目不得分叉");

    connection.shutdown().await;
    core.shutdown().await;
}

#[tokio::test]
async fn plan_chip_grill_applies_to_first_prompt_and_clears_with_chip() {
    use moc_protocol::GrillIntensity;

    let (core, connection, mut app, _events, _root) = app_with_core().await;
    let session_id = app.session.as_ref().unwrap().id.clone();
    let cycle = |app: &mut App| handle_key(app, &connection, KeyModifiers::ALT, KeyCode::Char('g'));
    app.prompt.insert_str_raw("/plan ");
    app.prompt_changed();
    assert!(app.status_label().contains("grill:off"));
    draw_frame(&mut app, 100, 24);
    let hit = app
        .key_hits
        .iter()
        .find(|hit| hit.modifiers == KeyModifiers::ALT && hit.code == KeyCode::Char('g'))
        .expect("Grill 档位应能点击")
        .area;
    handle_mouse_with_connection(&mut app, &connection, left_click(hit.x, hit.y));
    assert!(app.status_label().contains("grill:quick"));
    assert!(!app.session.as_ref().unwrap().plan_active);
    app.prompt.clear();
    app.prompt_changed();
    assert!(!app.status_label().contains("grill:"));

    app.prompt.insert_str_raw("/plan ");
    app.prompt_changed();
    assert!(app.status_label().contains("grill:off"));
    cycle(&mut app);
    cycle(&mut app);
    app.prompt.insert_str_raw("设计接口");
    app.prompt_changed();
    assert_eq!(app.prompt_text(), "/plan 设计接口");
    commit_prompt(&mut app, &connection);
    assert!(app.status_label().contains("grill:balanced"));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let loaded = connection
                .client
                .call::<SessionLoad>(SessionLoadParams {
                    session_id: session_id.clone(),
                    read_only: true,
                    max_entries: None,
                    omit_auxiliary: true,
                })
                .await
                .unwrap();
            if loaded.session.grill == GrillIntensity::Balanced {
                assert!(loaded.session.plan_active);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("首条提示应同时切入 Plan 并设置 Grill 强度");
    apply_update(&mut app, SessionUpdate::PlanModeChanged { active: true });
    assert!(app.status_label().contains("grill:balanced"));
    apply_update(
        &mut app,
        SessionUpdate::GrillChanged {
            intensity: GrillIntensity::Off,
        },
    );
    assert!(app.status_label().contains("grill:off"));
    apply_update(&mut app, SessionUpdate::PlanModeChanged { active: false });
    assert!(!app.status_label().contains("grill:"));

    connection.shutdown().await;
    core.shutdown().await;
}
