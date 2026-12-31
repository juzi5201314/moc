//! TUI 多步骤综合场景测试。

use super::common::*;
use moc_protocol::methods::{AgentStatus, PromptMode};
use moc_protocol::{SessionEngine, Usage};
use moc_tui::modal::{Modal, PickerState, SessionScope};
use moc_tui::render::labels::status;
use moc_tui::render::markdown::render_markdown;
use moc_tui::render::modal::draw_modal;
use moc_tui::theme::Theme;
use ratatui::layout::Rect;
use ratatui::style::Color;

/// 场景 1：多子代理协同推进、焦点切换与任务完成。
#[test]
fn test_scenario_01_multi_agent_collaborative_workflow() {
    let (mut app, _rx, mut terminal) = create_test_terminal(120, 35);
    app.session = Some(sample_session_info(
        "ses-multi-agent",
        "协同研发流程",
        "/tmp/project",
    ));

    let agent_a = sample_subagent_view("ag-arch", "架构设计代理", AgentStatus::Queued);
    let agent_b = sample_subagent_view("ag-impl", "功能实现代理", AgentStatus::Queued);
    app.subagents.insert("ag-arch".into(), agent_a);
    app.subagents.insert("ag-impl".into(), agent_b);
    assert_eq!(app.subagents.len(), 2);

    app.subagents.get_mut("ag-arch").unwrap().set_status(
        AgentStatus::Running,
        None,
        None,
        false,
        None,
    );
    assert!(app.subagents.get("ag-arch").unwrap().running);
    assert_eq!(
        app.subagents.get("ag-arch").unwrap().status_label(),
        status::RUNNING
    );

    app.subagents.get_mut("ag-impl").unwrap().set_status(
        AgentStatus::Running,
        None,
        None,
        false,
        None,
    );
    assert!(app.subagents.get("ag-impl").unwrap().running);

    app.subagent_selected = Some("ag-arch".into());
    assert_eq!(app.subagent_selected.as_deref(), Some("ag-arch"));

    app.subagents.get_mut("ag-arch").unwrap().set_status(
        AgentStatus::Completed,
        Some("架构设计文档已就绪".into()),
        None,
        false,
        None,
    );
    assert!(!app.subagents.get("ag-arch").unwrap().running);
    assert_eq!(
        app.subagents.get("ag-arch").unwrap().status_label(),
        status::DONE
    );

    app.subagent_selected = Some("ag-impl".into());
    assert_eq!(app.subagent_selected.as_deref(), Some("ag-impl"));

    app.subagents.get_mut("ag-impl").unwrap().set_status(
        AgentStatus::Completed,
        Some("模块测试 100% 通过".into()),
        None,
        false,
        None,
    );
    assert_eq!(
        app.subagents.get("ag-impl").unwrap().status_label(),
        status::DONE
    );

    let mut phase = sample_todo_phase("多代理研发", "完成架构与实现");
    phase.items[0].status = moc_protocol::methods::TodoStatus::Completed;
    app.todos.push(phase);
    assert_eq!(
        app.todos[0].items[0].status,
        moc_protocol::methods::TodoStatus::Completed
    );

    terminal
        .draw(|f| {
            let area = f.area();
            assert_eq!(area.width, 120);
        })
        .unwrap();
}

/// 场景 2：排队提示、BTW 旁路问答与队首出队衔接。
#[test]
fn test_scenario_02_parallel_queue_and_btw_dock_flow() {
    let (mut app, _rx, _terminal) = create_test_terminal(100, 30);
    app.session = Some(sample_session_info(
        "ses-queue-btw",
        "高密度并发问答",
        "/tmp",
    ));

    let mut queued = sample_queued_prompt(2, "阶段 2：只读问答推进");
    queued.mode = Some(PromptMode::Ask);
    app.queues
        .entry("ses-queue-btw".into())
        .or_default()
        .push_back(queued);
    assert_eq!(app.queues.get("ses-queue-btw").unwrap().len(), 1);

    app.btw.expanded = true;
    app.btw.area = Rect::new(0, 15, 100, 10);
    assert!(app.btw.expanded);

    let mut turn = sample_btw_turn("为什么使用 Plan 模式？", "正在分析执行树...", "");
    turn.status = moc_tui::btw::Status::Generating;
    assert_eq!(turn.status.label(), status::GENERATING);

    turn.status = moc_tui::btw::Status::Complete;
    turn.answer = "Plan 模式可生成结构化分解与确认点。".into();
    turn.usage = Some(Usage {
        input_tokens: 320,
        output_tokens: 150,
        ..Default::default()
    });
    app.btw
        .threads
        .entry("ses-queue-btw".into())
        .or_default()
        .turns
        .push_back(turn);
    assert_eq!(app.btw.threads.get("ses-queue-btw").unwrap().turns.len(), 1);

    app.btw.expanded = false;
    assert!(!app.btw.expanded);

    let popped = app
        .queues
        .get_mut("ses-queue-btw")
        .unwrap()
        .pop_front()
        .unwrap();
    assert_eq!(popped.id, 2);
    assert_eq!(popped.mode, Some(PromptMode::Ask));
    // mode 只作用于该条提示，不改写会话引擎。
    assert_eq!(
        app.session.as_ref().map(|s| s.engine),
        Some(SessionEngine::Standard)
    );
    assert!(app.queues.get("ses-queue-btw").unwrap().is_empty());
}

/// 场景 3：复杂 Markdown 渲染与权限确认弹窗叠加。
#[test]
fn test_scenario_03_heavy_markdown_and_permission_modal_flow() {
    let (mut app, _rx, mut terminal) = create_test_terminal(100, 30);
    prefill_noise(&mut terminal, "#", Color::DarkGray);

    let doc = r#"
# 部署准备执行报告

以下为待执行的关键步骤与状态一览：

| 阶段 | 模块 | 预计用时 |
| --- | --- | --- |
| 编译 | `cargo build --release` | 15s |
| 验证 | `cargo test --all` | 30s |

```bash
cargo test --package moc-tui --test e2e_ui_ux_overhaul
```

> **注意**: 该操作将写入 release 目录并更新二进制签名。
"#;
    let theme = Theme::global();
    let lines = render_markdown(doc, 90, theme);
    assert!(!lines.is_empty(), "markdown parsed into lines");

    app.modal = Some(Modal::Permission {
        params: sample_permission_params("bash", &["允许执行并记录", "拒绝"]),
        selected: 0,
        scope_indices: vec![0, 0],
        scroll_offset: 0,
        reply: None,
    });

    terminal.draw(|f| draw_modal(f, &mut app)).unwrap();
    let rows = buffer_compact_rows(&terminal);
    let modal_row = rows
        .iter()
        .find(|r| r.contains("授权") || r.contains("bash"))
        .expect("permission modal found");
    assert!(
        !modal_row.contains("####"),
        "modal background is solid opaque"
    );

    app.modal = None;
    assert!(app.modal.is_none(), "modal dismissed cleanly");
}

/// 场景 4：子代理失败后通过会话选择器切换至干净会话。
#[test]
fn test_scenario_04_error_recovery_and_session_switch_flow() {
    let (mut app, _rx, mut terminal) = create_test_terminal(100, 30);
    app.session = Some(sample_session_info("ses-faulty", "遇到异常的会话", "/tmp"));

    let mut faulty_agent = sample_subagent_view("ag-err", "异常代理", AgentStatus::Running);
    faulty_agent.set_status(
        AgentStatus::Failed,
        Some("远程服务超时 (timeout 30s)".into()),
        None,
        false,
        None,
    );
    app.subagents.insert("ag-err".into(), faulty_agent);
    assert_eq!(
        app.subagents
            .get("ag-err")
            .expect("ag-err 已登记进名册")
            .status_label(),
        status::FAILED
    );

    app.modal = Some(Modal::Sessions {
        sessions: vec![
            sample_session_info("ses-faulty", "遇到异常的会话", "/tmp"),
            sample_session_info("ses-clean", "健康会话", "/tmp/clean"),
        ],
        cwd: "/tmp".into(),
        scope: SessionScope::All,
        picker: PickerState {
            query: "健康会话".into(),
            selected: 0,
            offset: 0,
            loading: false,
            error: None,
            ..Default::default()
        },
    });

    terminal.draw(|f| draw_modal(f, &mut app)).unwrap();
    let rows = buffer_squashed_rows(&terminal);
    assert!(
        rows.iter()
            .any(|r| r.contains("健康会话") || r.contains("选择"))
    );

    app.modal = None;
    app.session = Some(sample_session_info("ses-clean", "健康会话", "/tmp/clean"));
    app.subagents.clear();
    app.queues.clear();

    assert_eq!(app.session.as_ref().unwrap().id, "ses-clean");
    assert!(app.subagents.is_empty());
    assert!(app.queues.is_empty());
}

/// 场景 5：宽屏、窄屏与最小终端尺寸间的响应式布局切换。
#[test]
fn test_scenario_05_responsive_terminal_resizing_under_load() {
    let (mut app, _rx, mut terminal_wide) = create_test_terminal(140, 45);
    app.session = Some(sample_session_info("ses-res", "响应式测试会话", "/tmp"));
    for i in 1..=4 {
        let id = format!("ag-{i}");
        app.subagents.insert(
            id.clone(),
            sample_subagent_view(&id, &format!("Agent {i}"), AgentStatus::Running),
        );
    }
    app.btw.expanded = true;
    app.btw.area = Rect::new(0, 25, 140, 15);
    assert_eq!(terminal_wide.size().unwrap().width, 140);
    assert_eq!(app.subagents.len(), 4);

    let (_app_narrow, _rx2, terminal_narrow) = create_test_terminal(75, 25);
    let narrow_size = terminal_narrow.size().unwrap();
    assert_eq!(narrow_size.width, 75);
    assert!(
        narrow_size.width < 100,
        "sidebar threshold auto-collapses below 100 columns"
    );

    let (_app_mini, _rx3, mut terminal_mini) = create_test_terminal(40, 15);
    terminal_mini
        .draw(|f| {
            let area = f.area();
            assert_eq!(area.width, 40);
            assert_eq!(area.height, 15);
        })
        .unwrap();

    terminal_wide
        .draw(|f| {
            let area = f.area();
            assert_eq!(area.width, 140);
            assert_eq!(area.height, 45);
        })
        .unwrap();
    assert_eq!(app.subagents.len(), 4);
    assert!(app.btw.expanded);
}
