use super::*;
use crate::session::fork::derive_fork_title;
use moc_protocol::methods::{PlanInfo, PlanStatus, SuspendReasonKind};

#[test]
fn derive_fork_title_appends_and_increments_without_stacking() {
    assert_eq!(derive_fork_title("修复登录"), "修复登录 (fork)");
    assert_eq!(derive_fork_title("修复登录 (fork)"), "修复登录 (fork 2)");
    assert_eq!(derive_fork_title("修复登录 (fork 2)"), "修复登录 (fork 3)");
    assert_eq!(derive_fork_title("修复登录 (fork 9)"), "修复登录 (fork 10)");

    let long = "a".repeat(80);
    let derived = derive_fork_title(&long);
    assert!(derived.ends_with(" (fork)"));
    assert!(derived.chars().count() <= 60);
}

#[tokio::test]
async fn fork_whole_session_strips_usage_and_runtime_entries_and_copies_sidecar() {
    let directory = tempfile::tempdir().expect("临时目录");
    let root = directory.path().join("sessions");
    let table = SessionTable::new(&root, true);
    let source = table
        .create(
            "/tmp/project",
            "p/model",
            SessionEngine::Standard,
            SessionPermission::Full,
            Some("原始会话"),
            SessionOrigin::root(),
            false,
        )
        .await
        .expect("创建源会话");

    let source_record = table.get(&source.id).await.expect("源记录");
    let source_uploads = source_record.paths.uploads();
    let upload_file = source_uploads.join("a".repeat(64)).join("spec.txt");
    std::fs::create_dir_all(upload_file.parent().unwrap()).expect("uploads dir");
    std::fs::write(&upload_file, "upload-content").expect("upload file");
    // 未提交提示和历史可以共享上传目录，甚至共享同一哈希目录。
    let private = upload_file.with_file_name("queue-only.txt");
    std::fs::write(&private, "仅待发可见").unwrap();
    let queue = source_record.paths.sidecar.join("queue");
    std::fs::create_dir_all(&queue).unwrap();
    std::fs::write(
        queue.join("payload"),
        format!("{} {}", private.display(), upload_file.display()),
    )
    .unwrap();
    std::fs::create_dir_all(source_record.paths.artifacts()).expect("artifacts dir");
    std::fs::write(source_record.paths.artifacts().join("note.md"), "v1").expect("artifact");
    std::fs::create_dir_all(source_record.paths.plans()).expect("plans dir");
    std::fs::write(source_record.paths.plans().join("p1.md"), "# Plan").expect("plan");
    std::fs::create_dir_all(source_record.paths.jobs()).expect("jobs dir");
    std::fs::write(source_record.paths.jobs().join("j1.log"), "runtime job").expect("job");

    let user_text = format!(
        "请看附件 <moc-attachment kind=\"file\" ref=\"#spec.txt\" path=\"{}\"/>",
        upload_file.display()
    );
    let anchor = table
        .append_message(&source.id, Message::user_text(user_text), None, None)
        .await
        .expect("用户消息");
    table
        .append_message(&source.id, Message::assistant_text("收到"), None, None)
        .await
        .expect("助手回复");
    table
        .append(
            &source.id,
            EntryPayload::Usage {
                model: "p/model".into(),
                usage: moc_llm::Usage {
                    input_tokens: 1000,
                    output_tokens: 200,
                    total_tokens: Some(1200),
                    cached_input_tokens: None,
                    cache_creation_input_tokens: None,
                    reasoning_tokens: None,
                },
                active_ms: 500,
                ttft_ms: Some(100),
                outcome: crate::service::CallOutcome::Finished(moc_llm::FinishReason::Stop),
            },
        )
        .await
        .expect("用量");
    table
        .append(
            &source.id,
            EntryPayload::SessionSuspend {
                reason: SuspendReasonKind::UserPaused,
                detail: Some("paused".into()),
                terminated_jobs: vec!["j1".into()],
            },
        )
        .await
        .expect("挂起记录");
    table
        .append_title(&source.id, "重命名后的源会话")
        .await
        .expect("改名");

    let (fork1, restored1) = table
        .fork(&source.id, None, None, false)
        .await
        .expect("整会话分叉");
    assert!(restored1.is_none());
    assert_ne!(fork1.id, source.id);
    assert_eq!(fork1.forked_from.as_deref(), Some(source.id.as_str()));
    assert_eq!(fork1.title, "重命名后的源会话 (fork)");

    let fork_record = table.get(&fork1.id).await.expect("分叉记录");
    {
        let state = fork_record.state.lock().await;
        assert!(state.model_usage.is_empty(), "历史模型用量必须归零");
        assert!(state.last_suspend.is_none(), "挂起运行态不得继承");
        assert_eq!(state.transcript.len(), 2);
        let copied_user = state.transcript[0].message.text();
        let expected_upload = fork_record
            .paths
            .uploads()
            .join("a".repeat(64))
            .join("spec.txt");
        assert!(
            copied_user.contains(&expected_upload.to_string_lossy().into_owned()),
            "上传附件路径必须重写到新会话 sidecar：{copied_user}"
        );
        assert!(expected_upload.exists());
        assert!(!expected_upload.with_file_name("queue-only.txt").exists());
        assert!(!fork_record.paths.sidecar.join("queue").exists());
    }

    // 静态 sidecar 已复制且与源会话写隔离；运行态 jobs 目录不得复制。
    let fork_artifact = fork_record.paths.artifacts().join("note.md");
    assert_eq!(std::fs::read_to_string(&fork_artifact).unwrap(), "v1");
    std::fs::write(&fork_artifact, "v2").expect("修改分叉工件");
    assert_eq!(
        std::fs::read_to_string(source_record.paths.artifacts().join("note.md")).unwrap(),
        "v1",
        "修改分叉工件不得影响源会话"
    );
    assert!(fork_record.paths.plans().join("p1.md").exists());
    assert!(!fork_record.paths.jobs().exists(), "jobs 目录不得复制");

    // 冷加载重放：校验新 transcript 磁盘格式与 parent_id 链完全自洽。
    let cold_table = SessionTable::new(&root, false);
    let cold_loaded = cold_table
        .load(&fork1.id, None)
        .await
        .expect("冷加载分叉会话");
    assert_eq!(cold_loaded.session.title, "重命名后的源会话 (fork)");
    assert_eq!(
        cold_loaded.session.forked_from.as_deref(),
        Some(source.id.as_str())
    );
    assert_eq!(cold_loaded.entries.len(), 2);

    // 连续分叉递增序号，自定义标题优先。
    let (fork2, _) = table
        .fork(&fork1.id, None, None, false)
        .await
        .expect("二次分叉");
    assert_eq!(fork2.title, "重命名后的源会话 (fork 2)");
    let (fork3, _) = table
        .fork(&source.id, None, Some("  自定义实验分支  "), false)
        .await
        .expect("自定义标题分叉");
    assert_eq!(fork3.title, "自定义实验分支");
    let (draft, restored) = table
        .fork(&source.id, Some(anchor.id()), None, false)
        .await
        .unwrap();
    let draft = table.get(&draft.id).await.unwrap();
    let path = draft.paths.uploads().join("a".repeat(64)).join("spec.txt");
    assert!(
        restored
            .unwrap()
            .message
            .text()
            .contains(path.to_str().unwrap())
    );
    assert!(path.is_file());
    assert!(!path.with_file_name("queue-only.txt").exists());
    assert!(!draft.paths.sidecar.join("queue").exists());
    assert!(private.exists() && upload_file.exists());
}

#[tokio::test]
async fn fork_at_assistant_and_user_messages_handles_cut_boundaries_and_empty_first_user() {
    let directory = tempfile::tempdir().expect("临时目录");
    let table = SessionTable::new(directory.path().join("sessions"), false);
    let source = table
        .create(
            "/tmp/project",
            "p/model",
            SessionEngine::Standard,
            SessionPermission::Full,
            Some("多轮对话"),
            SessionOrigin::root(),
            false,
        )
        .await
        .expect("创建源会话");

    let u1 = table
        .append_message(&source.id, Message::user_text("第一问"), None, None)
        .await
        .expect("u1");
    let a1 = table
        .append_message(
            &source.id,
            Message {
                role: Role::Assistant,
                content: moc_llm::message_content![ContentPart::ToolCall(ToolCall::new(
                    "call_1", "read", "{}"
                ))],
            },
            None,
            None,
        )
        .await
        .expect("a1");
    table
        .append_message(
            &source.id,
            Message::tool_result("call_1", "ok", false),
            Some(ToolExecution {
                approval: None,
                tool_call_id: "call_1".into(),
                status: ToolStatus::Completed,
                duration_ms: Some(10),
                diff: None,
                display: None,
            }),
            None,
        )
        .await
        .expect("t1");
    table
        .append(
            &source.id,
            EntryPayload::plan(
                &PlanInfo {
                    plan_id: "plan-1".into(),
                    title: "实施计划".into(),
                    path: "plan://plan-1.md".into(),
                    markdown: "# Plan".into(),
                    status: PlanStatus::Submitted,
                    version: 1,
                    previous_plan_id: None,
                    annotations: Vec::new(),
                },
                PlanStatus::Submitted,
            ),
        )
        .await
        .expect("plan");
    let u2 = table
        .append_message(&source.id, Message::user_text("第二问"), None, None)
        .await
        .expect("u2");
    table
        .append_message(&source.id, Message::assistant_text("第二答"), None, None)
        .await
        .expect("a2");

    // 1. 助手消息处分叉：包含该助手消息、对应工具结果及紧随的计划条目，排除第二轮。
    let (at_a1, restored_a1) = table
        .fork(&source.id, Some(a1.id()), None, false)
        .await
        .expect("助手处分叉");
    assert!(restored_a1.is_none());
    let loaded_a1 = table.load(&at_a1.id, None).await.expect("加载助手分叉");
    assert_eq!(loaded_a1.entries.len(), 3, "应包含 u1 + a1 + t1");
    assert_eq!(loaded_a1.plans.len(), 1, "紧随工具结果的计划应一并保留");

    // 2. 第二条用户消息处分叉（Fork & edit）：保留第一轮、排除 u2 并返回 restored_user。
    let (at_u2, restored_u2) = table
        .fork(&source.id, Some(u2.id()), None, false)
        .await
        .expect("u2 分叉");
    let restored_u2 = restored_u2.expect("用户消息分叉应返回回填消息");
    assert_eq!(restored_u2.message.text(), "第二问");
    let loaded_u2 = table.load(&at_u2.id, None).await.expect("加载 u2 分叉");
    assert_eq!(loaded_u2.entries.len(), 3);

    // 3. 首条用户消息处分叉：空历史延迟写入磁盘，仍驻留内存并可加载，且返回首条提问。
    let (at_u1, restored_u1) = table
        .fork(&source.id, Some(u1.id()), None, false)
        .await
        .expect("u1 分叉");
    assert_eq!(restored_u1.expect("回填 u1").message.text(), "第一问");
    let rec_u1 = table.get(&at_u1.id).await.expect("内存记录存在");
    assert!(!rec_u1.is_persisted().await, "空分叉应与新会话一样延迟落盘");
    let loaded_u1 = table.load(&at_u1.id, None).await.expect("空分叉可加载");
    assert!(loaded_u1.entries.is_empty());

    // 源会话必须完全不受影响。
    let source_loaded = table.load(&source.id, None).await.expect("源会话完好");
    assert_eq!(source_loaded.entries.len(), 5);
}

#[tokio::test]
async fn fork_rejects_subagent_and_reads_fresh_disk_entries_after_owner_unloads() {
    let directory = tempfile::tempdir().expect("临时目录");
    let root = directory.path().join("sessions");
    let writer = SessionTable::new(&root, true);
    let parent = writer
        .create(
            "/tmp/project",
            "p/model",
            SessionEngine::Standard,
            SessionPermission::Full,
            Some("父会话"),
            SessionOrigin::root(),
            false,
        )
        .await
        .expect("父会话");
    let child = writer
        .create(
            "/tmp/project",
            "p/model",
            SessionEngine::Standard,
            SessionPermission::Full,
            Some("子代理"),
            SessionOrigin::spawned(parent.id.clone(), 1, None),
            false,
        )
        .await
        .expect("子代理");
    assert!(
        writer.fork(&child.id, None, None, false).await.is_err(),
        "子代理会话必须拒绝分叉"
    );

    // 写者独占时另一个 Core 不得加载或分叉，卸载后应读到最后一次追加。
    let parent_rec = writer.get(&parent.id).await.unwrap();
    writer
        .ensure_write_lease(&parent.id, &parent_rec, "tui")
        .await
        .expect("写者拿锁");
    writer
        .append_message(&parent.id, Message::user_text("第一条"), None, None)
        .await
        .unwrap();

    let reader = SessionTable::new(&root, true);
    let error = reader.load(&parent.id, None).await.unwrap_err();
    assert!(error.to_string().contains("SESSION_LOCKED"));
    writer
        .append_message(
            &parent.id,
            Message::assistant_text("新落盘回复"),
            None,
            None,
        )
        .await
        .unwrap();
    let error = reader
        .fork(&parent.id, None, None, false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("SESSION_LOCKED"));
    assert!(writer.holds_write_lease(&parent.id));
    writer.unload(&parent.id).await.unwrap();
    let (forked, _) = reader
        .fork(&parent.id, None, None, false)
        .await
        .expect("写者卸载后允许分叉");
    let loaded = reader.load(&forked.id, None).await.expect("加载分叉");
    assert_eq!(loaded.entries.len(), 2, "分叉必须包含磁盘最新写入");
    assert_eq!(loaded.entries[1].message.text(), "新落盘回复");
}
