use crate::session::entries::Entry;
use moc_llm::FinishReason;
use moc_llm::Role;
use moc_llm::{ContentPart, ToolCall};

use super::*;
use crate::compact::replay::model_messages;
use crate::session::entries::EntryPayload;

fn message_entry(message: Message, finish_reason: Option<FinishReason>, at_ms: u64) -> Entry {
    Entry::from_payload(
        EntryPayload::Message {
            message,
            tool: None,
            finish_reason,
            agent: None,
            goal: None,
        },
        "parent".into(),
        at_ms,
    )
}

fn assistant_call(id: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: moc_llm::message_content![ContentPart::ToolCall(ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: "{}".into(),
        })],
    }
}

/// 尾部判定只认正向标记：自然 Stop / EndTurn 工具结果为真，
/// 失败、中断与普通工具批次一律为假。
#[test]
fn turn_completed_only_accepts_positive_markers() {
    // 自然结束：assistant + Stop，无工具调用。
    assert!(turn_completed(&[
        message_entry(Message::user_text("问"), None, 1),
        message_entry(Message::assistant_text("答"), Some(FinishReason::Stop), 2,),
    ]));
    // Stop 后跟记账条目（Usage/ModelChange 等非消息条目）：仍然算正常结束。
    assert!(turn_completed(&[
        message_entry(Message::assistant_text("答"), Some(FinishReason::Stop), 1,),
        Entry::from_payload(
            EntryPayload::ModelChange {
                model: "p/m".into(),
            },
            "parent".into(),
            2,
        ),
    ]));
    // EndTurn 收尾：工具结果带 Stop，同批剩余调用的「未执行」占位跟在后面。
    assert!(turn_completed(&[
        message_entry(assistant_call("call_a"), None, 1),
        message_entry(
            Message::tool_result("call_a", "done", false),
            Some(FinishReason::Stop),
            2,
        ),
        message_entry(Message::tool_result("call_b", "未执行", false), None, 3),
    ]));
    // 工具批次跑完但没有标记：下一次模型请求失败，可重试。
    assert!(!turn_completed(&[
        message_entry(assistant_call("call_a"), None, 1),
        message_entry(Message::tool_result("call_a", "done", false), None, 2),
    ]));
    // 尾部是用户消息：上游请求直接失败，什么都没落库。
    assert!(!turn_completed(&[message_entry(
        Message::user_text("问"),
        None,
        1
    )]));
    // 非正常结束的 assistant：Length、Cancelled 都可重试。
    for reason in [FinishReason::Length, FinishReason::Cancelled] {
        assert!(!turn_completed(&[message_entry(
            Message::assistant_text("半截"),
            Some(reason),
            1,
        )]));
    }
    // assistant 带工具调用（即使标了 Stop 也不认）、空回复与空 transcript。
    assert!(!turn_completed(&[message_entry(
        assistant_call("call_a"),
        Some(FinishReason::Stop),
        1,
    )]));
    assert!(!turn_completed(&[message_entry(
        Message::assistant_text(""),
        Some(FinishReason::Stop),
        1,
    )]));
    assert!(!turn_completed(&[message_entry(
        Message::assistant_text("  \n\t "),
        Some(FinishReason::Stop),
        1,
    )]));
    assert!(!turn_completed(&[]));
}

fn bench_resolved_model(selector: &str, api: &str) -> crate::ResolvedModel {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("home")).unwrap();
    let (provider, name) = selector.split_once('/').unwrap();
    let body = format!(
        "[models.roles]\ndefault='{selector}'\nexplore='{selector}'\nplan='{selector}'\n\
         [providers.{provider}]\napi='{api}'\nbase_url='https://example.invalid'\n\
         [providers.{provider}.models.'{name}']\n"
    );
    std::fs::write(dir.path().join("home/config.toml"), body).unwrap();
    let config = crate::config::ResolvedConfig::load(&crate::CoreConfig {
        home: dir.path().join("home"),
        cwd: dir.path().to_owned(),
        user_home: Some(dir.path().join("userhome")),
        overlays: Vec::new(),
        session_dir: None,
        client: moc_llm::Client::new(),
        ptc_worker: None,
    })
    .unwrap();
    config.resolve_model(selector).unwrap()
}

fn realistic_tools() -> Vec<moc_llm::ToolDef> {
    (0..24)
        .map(|i| moc_llm::ToolDef {
            name: format!("mcp_tool_{i:02}"),
            description: Some(format!(
                "Execute structured operation #{i} across workspace files with pagination, filtering, and validation."
            )),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute or workspace-relative file path to inspect or update." },
                    "query": { "type": "string", "description": "Search pattern or filter expression." },
                    "limit": { "type": "integer", "description": "Maximum number of results to return.", "default": 50 },
                    "include_context": { "type": "boolean", "description": "Whether to include surrounding lines." },
                    "options": {
                        "type": "object",
                        "properties": {
                            "recursive": { "type": "boolean" },
                            "encoding": { "type": "string", "enum": ["utf-8", "latin1"] }
                        }
                    }
                },
                "required": ["path"]
            }),
            strict: Some(true),
        })
        .collect()
}

fn realistic_system() -> Vec<Message> {
    vec![
        Message::system(
            "You are an expert software engineering assistant operating inside a repository. \
             Follow coding conventions, keep changes minimal, verify with tests, and inspect files before editing.\n"
                .repeat(40),
        ),
        Message::system(
            "Workspace layout and tool guidance: prefer targeted reads, batch independent tool calls, \
             avoid destructive git commands, and summarize verification results clearly.\n"
                .repeat(25),
        ),
    ]
}

fn seed_realistic_session(model_selector: &str) -> crate::session::state::SessionState {
    use crate::session::entries::SessionOrigin;
    use moc_protocol::methods::{
        AgentMessageMeta, AgentMessageOutcome, BashCommand, SessionEngine, SessionPermission,
    };

    let header = Entry::header(
        "ses_bench_0001".into(),
        "/tmp".into(),
        model_selector.into(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "bench".into(),
        1,
    );
    let mut state = crate::session::state::SessionState::from_entries(vec![header]).unwrap();
    let mut parent = state.last_entry_id.clone();
    let mut ts = 10u64;

    // 预置 60 条历史（含普通对话、工具调用/结果、bash 与 agent 包装消息）。
    for i in 0..18 {
        let user = Entry::from_payload(
            EntryPayload::Message {
                message: Message::user_text(format!(
                    "Step {i}: inspect module_{i}.rs and explain how token accounting interacts with replay. {}",
                    "context detail ".repeat(24)
                )),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            parent.clone(),
            ts,
        );
        parent = user.id().to_owned();
        ts += 1;
        state.apply_entry(user);

        let call_id = format!("call_seed_{i}");
        let assistant = Entry::from_payload(
            EntryPayload::Message {
                message: Message {
                    role: Role::Assistant,
                    content: moc_llm::message_content![
                        ContentPart::Text(format!("Checking module_{i}.rs now.")),
                        ContentPart::ToolCall(ToolCall {
                            id: call_id.clone(),
                            name: "read".into(),
                            arguments: serde_json::json!({ "path": format!("src/module_{i}.rs") })
                                .to_string(),
                        }),
                    ],
                },
                tool: None,
                finish_reason: Some(FinishReason::ToolCalls),
                agent: None,
                goal: None,
            },
            parent.clone(),
            ts,
        );
        parent = assistant.id().to_owned();
        ts += 1;
        state.apply_entry(assistant);

        let tool_res = Entry::from_payload(
            EntryPayload::Message {
                message: Message::tool_result(
                    call_id,
                    format!("fn module_{i}() {{ /* {} */ }}", "body line; ".repeat(60)),
                    false,
                ),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            parent.clone(),
            ts,
        );
        parent = tool_res.id().to_owned();
        ts += 1;
        state.apply_entry(tool_res);
    }

    for i in 0..3 {
        let bash = Entry::Message {
            id: crate::ids::entry_id(),
            parent_id: Some(parent.clone()),
            at_ms: ts,
            message: Message::user_text(format!("cargo test output {i}\n{}", "ok ... ".repeat(50))),
            tool: None,
            recovery: None,
            evidence: None,
            finish_reason: None,
            failure: None,
            bash: Some(BashCommand {
                command: format!("cargo test module_{i}"),
                exclude_from_context: false,
            }),
            agent: None,
            agent_result: None,
            goal: None,
            reminder: None,
            job_notice: None,
            swarm_wake: None,
            response: None,
            user_input: None,
            turn: None,
            context_anchor: None,
        };
        parent = bash.id().to_owned();
        ts += 1;
        state.apply_entry(bash);

        let agent = Entry::from_payload(
            EntryPayload::Message {
                message: Message::user_text(format!(
                    "Subagent report {i}: {}",
                    "analysis finding ".repeat(40)
                )),
                tool: None,
                finish_reason: None,
                agent: Some(AgentMessageMeta {
                    from_id: format!("ses_child_{i}"),
                    from_title: format!("worker-{i}"),
                    delivery: AgentMessageOutcome::Injected,
                }),
                goal: None,
            },
            parent.clone(),
            ts,
        );
        parent = agent.id().to_owned();
        ts += 1;
        state.apply_entry(agent);
    }

    state
}

#[test]
#[ignore = "手工基准测试：cargo test -p moc-core --lib service::prompt::tests::bench_turn_inputs_20_turns -- --ignored --nocapture"]
fn bench_turn_inputs_20_turns() {
    let model = bench_resolved_model("p/gpt-4o", "openai_chat");
    let tools = realistic_tools();
    let system = realistic_system();
    let mut state = seed_realistic_session(&model.selector);
    let mut ts = 10_000u64;

    let total_start = std::time::Instant::now();
    let fixed_tokens = {
        let counter = compact::TokenCounter::for_model(&model);
        counter
            .messages_tokens(&system)
            .saturating_add(counter.tools_tokens(&tools))
    };
    let mut lock_hold = std::time::Duration::ZERO;
    let mut last_context_tokens = 0u64;
    let mut last_local_tokens = 0u64;

    for turn in 0..20usize {
        let lock_start = std::time::Instant::now();
        let inputs = turn_inputs(&state, &system, &model, fixed_tokens);
        lock_hold += lock_start.elapsed();
        last_context_tokens = inputs.context_tokens;
        last_local_tokens = inputs.estimated_input_tokens;

        let call_id = format!("call_turn_{turn}");
        let response = Entry::Message {
            id: crate::ids::entry_id(),
            parent_id: Some(state.last_entry_id.clone()),
            at_ms: ts,
            message: Message {
                role: Role::Assistant,
                content: moc_llm::message_content![
                    ContentPart::Text(format!("Turn {turn} analysis and next tool call.")),
                    ContentPart::ToolCall(ToolCall {
                        id: call_id.clone(),
                        name: "mcp_tool_00".into(),
                        arguments: serde_json::json!({ "path": format!("src/turn_{turn}.rs") })
                            .to_string(),
                    }),
                ],
            },
            tool: None,
            recovery: None,
            evidence: None,
            finish_reason: Some(FinishReason::ToolCalls),
            failure: None,
            bash: None,
            agent: None,
            agent_result: None,
            goal: None,
            reminder: None,
            job_notice: None,
            swarm_wake: None,
            response: Some(moc_protocol::ResponseMeta {
                model: model.selector.clone(),
                block_ids: Vec::new(),
                text_spans: Vec::new(),
                reasoning_duration_ms: None,
                reasoning_tokens: None,
            }),
            user_input: None,
            turn: None,
            context_anchor: Some(Box::new(crate::session::entries::PersistedContextAnchor {
                model: crate::config::model::request_selector(&model.selector).to_owned(),
                input_tokens: inputs.estimated_input_tokens,
                replayed_output_tokens: 48,
                fixed_tokens: inputs.fixed_tokens,
                estimated_input_tokens: inputs.estimated_input_tokens,
            })),
        };
        ts += 1;
        state.apply_entry(response);

        let tool_res = Entry::from_payload(
            EntryPayload::Message {
                message: Message::tool_result(
                    call_id,
                    format!("turn {turn} result: {}", "output token ".repeat(35)),
                    false,
                ),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            state.last_entry_id.clone(),
            ts,
        );
        ts += 1;
        state.apply_entry(tool_res);
    }

    let total_elapsed = total_start.elapsed();
    eprintln!(
        "BENCH_20_TURNS total_ms={:.3} lock_hold_ms={:.3} last_context_tokens={} last_local_tokens={}",
        total_elapsed.as_secs_f64() * 1000.0,
        lock_hold.as_secs_f64() * 1000.0,
        last_context_tokens,
        last_local_tokens
    );
}

/// 验证 `turn_inputs` 与全量重算基线在无锚点、多轮锚定、跨模型切换与浏览器预设压缩下保持精确一致。
#[test]
fn turn_inputs_parity_across_anchored_unanchored_model_switch_and_browser_preset() {
    use crate::session::entries::{AgentSessionMeta, SessionOrigin};
    use moc_protocol::methods::{SessionEngine, SessionPermission};

    let full_scan_expected = |state: &crate::session::state::SessionState,
                              system: &[Message],
                              model: &crate::ResolvedModel,
                              tools: &[moc_llm::ToolDef]| {
        let mut messages = model_messages(state, Some(system), Some(model));
        if state.session.agent_preset.as_deref() == Some(crate::agents::preset::BROWSER_ROLE) {
            crate::tools::browser::compact_browser_messages(&mut messages[system.len()..]);
        }
        let counter = compact::TokenCounter::for_model(model);
        let fixed_tokens = counter
            .messages_tokens(system)
            .saturating_add(counter.tools_tokens(tools));
        let history_tokens =
            compact::cached_messages_tokens_with(state, &messages[system.len()..], counter);
        let measurement = compact::context_measurement_from_local(
            state,
            history_tokens,
            fixed_tokens,
            Some(model),
            counter,
        );
        (
            fixed_tokens,
            measurement.total_tokens,
            measurement.local_total_tokens,
        )
    };

    let model_gpt = bench_resolved_model("p/gpt-4o", "openai_chat");
    let model_claude = bench_resolved_model("anthropic/claude-sonnet-4-5", "anthropic_messages");
    let tools = realistic_tools();
    let system = realistic_system();
    let fixed_gpt = {
        let counter = compact::TokenCounter::for_model(&model_gpt);
        counter
            .messages_tokens(&system)
            .saturating_add(counter.tools_tokens(&tools))
    };
    let fixed_claude = {
        let counter = compact::TokenCounter::for_model(&model_claude);
        counter
            .messages_tokens(&system)
            .saturating_add(counter.tools_tokens(&tools))
    };

    // 1. 首轮无锚点 + 连续 4 轮锚定（包含 bash 与 agent 包装消息）。
    let mut state = seed_realistic_session(&model_gpt.selector);
    let mut ts = 20_000u64;
    for turn in 0..5usize {
        let inputs = turn_inputs(&state, &system, &model_gpt, fixed_gpt);
        let (exp_fixed, exp_ctx, exp_local) =
            full_scan_expected(&state, &system, &model_gpt, &tools);
        assert_eq!(inputs.fixed_tokens, exp_fixed, "turn {turn} fixed_tokens");
        assert_eq!(inputs.context_tokens, exp_ctx, "turn {turn} context_tokens");
        assert_eq!(
            inputs.estimated_input_tokens, exp_local,
            "turn {turn} estimated_input_tokens"
        );

        let call_id = format!("call_parity_{turn}");
        let response = Entry::Message {
            id: crate::ids::entry_id(),
            parent_id: Some(state.last_entry_id.clone()),
            at_ms: ts,
            message: Message {
                role: Role::Assistant,
                content: moc_llm::message_content![
                    ContentPart::Text(format!("Parity turn {turn}")),
                    ContentPart::ToolCall(ToolCall {
                        id: call_id.clone(),
                        name: "mcp_tool_00".into(),
                        arguments: "{}".into(),
                    }),
                ],
            },
            tool: None,
            recovery: None,
            evidence: None,
            finish_reason: Some(FinishReason::ToolCalls),
            failure: None,
            bash: None,
            agent: None,
            agent_result: None,
            goal: None,
            reminder: None,
            job_notice: None,
            swarm_wake: None,
            response: Some(moc_protocol::ResponseMeta {
                model: model_gpt.selector.clone(),
                block_ids: Vec::new(),
                text_spans: Vec::new(),
                reasoning_duration_ms: None,
                reasoning_tokens: None,
            }),
            user_input: None,
            turn: None,
            context_anchor: Some(Box::new(crate::session::entries::PersistedContextAnchor {
                model: crate::config::model::request_selector(&model_gpt.selector).to_owned(),
                input_tokens: inputs.estimated_input_tokens + 120,
                replayed_output_tokens: 40,
                fixed_tokens: inputs.fixed_tokens,
                estimated_input_tokens: inputs.estimated_input_tokens,
            })),
        };
        ts += 1;
        state.apply_entry(response);
        let batch = batch_measurement(&state, &model_gpt, fixed_gpt);
        assert!(batch.anchored);
        assert_eq!(batch.total_tokens, inputs.estimated_input_tokens + 120 + 40);

        let tool_res = Entry::from_payload(
            EntryPayload::Message {
                message: Message::tool_result(call_id, format!("tool result {turn}"), false),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            state.last_entry_id.clone(),
            ts,
        );
        ts += 1;
        state.apply_entry(tool_res);
    }

    // 2. 切换不同词表家族模型时自动回退并保持精确一致。
    let switched = turn_inputs(&state, &system, &model_claude, fixed_claude);
    let (exp_fixed, exp_ctx, exp_local) =
        full_scan_expected(&state, &system, &model_claude, &tools);
    assert_eq!(switched.fixed_tokens, exp_fixed);
    assert_eq!(switched.context_tokens, exp_ctx);
    assert_eq!(switched.estimated_input_tokens, exp_local);
    let batch = batch_measurement(&state, &model_claude, fixed_claude);
    assert!(!batch.anchored);
    assert_eq!(batch.total_tokens, exp_local);
    state.anchor.as_mut().unwrap().input_tokens = 1;
    let invalid = batch_measurement(&state, &model_gpt, fixed_gpt);
    assert!(!invalid.anchored);
    assert_eq!(
        invalid.total_tokens,
        full_scan_expected(&state, &system, &model_gpt, &tools).2
    );

    // 3. 浏览器子代理预设折叠锚点前 ARIA 快照时必须回退全量扫描，不能复用未折叠的锚点本地估算。
    let mut browser_header = Entry::header(
        "ses_browser_parity".into(),
        "/tmp".into(),
        model_gpt.selector.clone(),
        SessionEngine::Standard,
        SessionPermission::Full,
        SessionOrigin::root(),
        "browser".into(),
        1,
    );
    if let Entry::Header { agent, .. } = &mut browser_header {
        *agent = Some(AgentSessionMeta {
            preset: Some(crate::agents::preset::BROWSER_ROLE.into()),
            read_only: false,
            tool_policy: None,
            prompt: None,
            output_schema: None,
            workflow_run: None,
            swarm: None,
            boost: None,
        });
    }
    let mut browser_state =
        crate::session::state::SessionState::from_entries(vec![browser_header]).unwrap();
    let mut b_ts = 100u64;
    for step in 0..4usize {
        let call_id = format!("call_browser_{step}");
        let req = Entry::Message {
            id: crate::ids::entry_id(),
            parent_id: Some(browser_state.last_entry_id.clone()),
            at_ms: b_ts,
            message: Message {
                role: Role::Assistant,
                content: moc_llm::message_content![ContentPart::ToolCall(ToolCall {
                    id: call_id.clone(),
                    name: "browser_run".into(),
                    arguments: "{}".into(),
                })],
            },
            tool: None,
            recovery: None,
            evidence: None,
            finish_reason: Some(FinishReason::ToolCalls),
            failure: None,
            bash: None,
            agent: None,
            agent_result: None,
            goal: None,
            reminder: None,
            job_notice: None,
            swarm_wake: None,
            response: Some(moc_protocol::ResponseMeta {
                model: model_gpt.selector.clone(),
                block_ids: Vec::new(),
                text_spans: Vec::new(),
                reasoning_duration_ms: None,
                reasoning_tokens: None,
            }),
            user_input: None,
            turn: None,
            context_anchor: (step == 2).then(|| {
                Box::new(crate::session::entries::PersistedContextAnchor {
                    model: crate::config::model::request_selector(&model_gpt.selector).to_owned(),
                    input_tokens: 9_000,
                    replayed_output_tokens: 30,
                    fixed_tokens: fixed_gpt,
                    estimated_input_tokens: 9_500,
                })
            }),
        };
        b_ts += 1;
        browser_state.apply_entry(req);

        let snap = format!(
            "step {step} <untrusted_page_content>\n{}\n</untrusted_page_content>\nartifact://browser/shot_{step}.png",
            "aria-node button link text ".repeat(120)
        );
        let res = Entry::from_payload(
            EntryPayload::Message {
                message: Message::tool_result_with_images(
                    call_id,
                    snap,
                    false,
                    vec![moc_llm::ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    }],
                ),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            browser_state.last_entry_id.clone(),
            b_ts,
        );
        b_ts += 1;
        browser_state.apply_entry(res);
    }

    let browser_inputs = turn_inputs(&browser_state, &system, &model_gpt, fixed_gpt);
    let (exp_fixed, exp_ctx, exp_local) =
        full_scan_expected(&browser_state, &system, &model_gpt, &tools);
    assert_eq!(browser_inputs.fixed_tokens, exp_fixed);
    assert_eq!(browser_inputs.context_tokens, exp_ctx);
    assert_eq!(browser_inputs.estimated_input_tokens, exp_local);

    let mut sources = Vec::new();
    let view = compact::projection::ModelView::project(
        &browser_state,
        &model_gpt,
        &system,
        Some(&mut sources),
    );
    assert!(view.folded);
    let (per_message, history, measured) = view.breakdown(fixed_gpt);
    assert!(measured.anchored);
    assert_ne!(measured.total_tokens, measured.local_total_tokens);
    assert!(compact::projection::try_measure(&browser_state, &model_gpt, fixed_gpt).is_none());
    assert_eq!(per_message.iter().sum::<u64>(), history);
    assert_eq!(history + fixed_gpt, browser_inputs.estimated_input_tokens);
    assert_eq!(measured.total_tokens, browser_inputs.context_tokens);
    assert_eq!(
        measured,
        batch_measurement(&browser_state, &model_gpt, fixed_gpt)
    );
    let inspected = view.messages;
    let rebuilt = compact::projection::turn_history(&browser_state, &model_gpt, &system, None);
    let borrowed = compact::projection::turn_history(
        &browser_state,
        &model_gpt,
        &system,
        Some(&browser_inputs.messages),
    );
    assert!(matches!(borrowed, std::borrow::Cow::Borrowed(_)));
    assert_eq!(borrowed, rebuilt);
    let sent = &browser_inputs.messages[system.len()..];
    assert_eq!(per_message.len(), sent.len());
    assert_eq!(sent.iter().flat_map(Message::tool_results).count(), 4);
    assert!(browser_inputs.messages.starts_with(&system));
    let images = |messages: &[Message]| {
        messages
            .iter()
            .flat_map(Message::tool_results)
            .map(|r| r.images.len())
            .sum::<usize>()
    };
    assert_eq!(
        (images(sent), images(&inspected), images(&rebuilt)),
        (2, 2, 2)
    );
    assert_eq!(inspected, browser_inputs.messages);
    assert_eq!(rebuilt, sent);
    assert_eq!(sources.len(), inspected.len());
    for (step, result) in sent.iter().flat_map(Message::tool_results).enumerate() {
        assert_eq!(result.images.is_empty(), step < 2);
        assert_eq!(
            result.content.contains("older ARIA snapshot compacted"),
            step < 2
        );
        assert!(
            result
                .content
                .contains(&format!("artifact://browser/shot_{step}.png"))
        );
        let index = step * 2 + 1;
        let source = &sources[system.len() + index];
        let original = &browser_state.transcript[index];
        assert!(source.origin == compact::replay::ContextOrigin::Tool);
        assert!(source.label.ends_with(&original.id));
        let raw = original.message.tool_results().next().unwrap();
        assert_eq!(raw.images.len(), 1);
        assert!(raw.content.contains("<untrusted_page_content>"));
    }
}
