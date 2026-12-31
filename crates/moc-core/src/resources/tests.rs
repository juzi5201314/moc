use super::*;

fn test_paths(root: &Path) -> SessionPaths {
    SessionPaths::new(root.join("transcript.jsonl"), root.join("sidecar"))
}

fn context_of<'a>(
    paths: &'a SessionPaths,
    cwd: &'a Path,
    skills: &'a SkillIndex,
    sessions: &'a SessionTable,
) -> ResourceContext<'a> {
    ResourceContext {
        session_id: "ses_1",
        cwd,
        paths,
        skills,
        sessions,
        tools: None,
    }
}

#[test]
fn skill_completion_shares_fuzzy_ranking_and_keeps_resource_paths() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("SKILL.md"), "技能正文").unwrap();
    fs::write(root.path().join("guide.md"), "技能附带资料").unwrap();
    let paths = test_paths(root.path());
    let mut skills = SkillIndex::empty();
    for (name, description) in [
        ("alpha", "moc 工作区维护"),
        ("better-moc", "代码审查与性能分析"),
        ("other", "不相关的技能"),
    ] {
        skills.insert_builtin(crate::skills::SkillMeta {
            name: name.into(),
            description: description.into(),
            when_to_use: None,
            globs: Vec::new(),
            model_invocable: true,
            base_dir: root.path().to_owned(),
            source: "测试".into(),
        });
    }
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let context = context_of(&paths, root.path(), &skills, &sessions);
    for query in ["", "be", "moc", "bm", "审查", "不存在"] {
        let dollar = ResourceRouter::complete(&context, &format!("${query}"), None).unwrap();
        let uri = ResourceRouter::complete(&context, &format!("skill://{query}"), None).unwrap();
        assert_eq!(dollar, uri, "两种入口必须共用搜索结果：{query}");
        if query.is_empty() {
            assert_eq!(uri.len(), 3, "加号入口与裸 $ 必须列出技能");
            assert_eq!(uri[0].label, "alpha");
            assert!(uri.iter().all(|candidate| candidate.matches.is_empty()));
        }
        if matches!(query, "be" | "moc" | "bm" | "审查") {
            assert_eq!(uri[0].uri, "skill://better-moc");
            assert!(uri[0].append_space);
        }
        if query == "moc" {
            assert_eq!(uri[0].matches, [7, 8, 9]);
            assert_eq!(uri[1].label, "alpha", "描述命中必须排在名称命中之后");
            assert!(uri[1].matches.is_empty());
        }
        if query == "不存在" {
            assert!(uri.is_empty());
        }
    }
    let bundled = ResourceRouter::complete(&context, "skill://better-moc/", None).unwrap();
    assert_eq!(bundled[0].uri, "skill://better-moc/guide.md");
}

#[test]
fn artifact_uri_round_trips_without_a_session_segment() {
    let root = tempfile::tempdir().unwrap();
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.jobs()).unwrap();
    fs::create_dir_all(paths.artifacts()).unwrap();
    let path = paths.artifacts().join("out.txt");
    fs::write(&path, "payload").unwrap();
    let store = ArtifactStore::new(paths.clone());
    let uri = store.uri_for_path(&path).unwrap();
    assert_eq!(uri, "artifact://artifacts/out.txt");
    assert_eq!(
        store.resolve_uri(&uri).unwrap().backing,
        ResourceBacking::File(path.canonicalize().unwrap())
    );
    // 猜错形状时必须一次说清正确形状与 URI 的来源，避免模型靠试错猜测。
    let wrong_kind = store.resolve_uri("artifact://tmp/out.txt").unwrap_err();
    assert_eq!(wrong_kind.code, "E_ARTIFACT_URI");
    assert!(wrong_kind.message.contains("artifact://jobs/<file>"));
    assert!(wrong_kind.message.contains("`job` op=list"));
    // 旧形状（会话段）同样落在这条错误上：一条消息就说明新形状。
    let old_shape = store
        .resolve_uri("artifact://ses_1/jobs/job_1.log")
        .unwrap_err();
    assert_eq!(old_shape.code, "E_ARTIFACT_URI");
    assert!(old_shape.message.contains("artifact://jobs/<file>"));
    let extra_segment = store.resolve_uri("artifact://jobs/a/b.log").unwrap_err();
    assert_eq!(extra_segment.code, "E_ARTIFACT_URI");
    let hidden = store.resolve_uri("artifact://jobs/.job_1.log").unwrap_err();
    assert_eq!(hidden.code, "E_ARTIFACT_PATH");
    let missing = store.resolve_uri("artifact://jobs/job_9.log").unwrap_err();
    assert_eq!(missing.code, "E_ARTIFACT_NOT_FOUND");
}

/// 两个 kind 目录都能作为命名空间列出：列表给 read，entries 给 grep 扫描。
#[test]
fn artifact_namespaces_list_files_and_expose_scan_entries() {
    let root = tempfile::tempdir().unwrap();
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.jobs()).unwrap();
    fs::create_dir_all(paths.artifacts()).unwrap();
    fs::write(paths.jobs().join("job_1.log"), "alpha\n").unwrap();
    fs::write(paths.jobs().join(".hidden.log"), "noise\n").unwrap();
    fs::write(paths.artifacts().join("out.txt"), "payload").unwrap();
    let store = ArtifactStore::new(paths.clone());

    let root_ns = store.resolve_uri("artifact://").unwrap();
    let ResourceBacking::Namespace { listing, entries } = &root_ns.backing else {
        panic!("artifact:// 必须是命名空间：{:?}", root_ns.backing);
    };
    assert_eq!(
        listing,
        "artifact://artifacts  1 files\nartifact://widgets  0 files\nartifact://sketches  0 files\nartifact://images  0 files\nartifact://outputs  0 files\nartifact://jobs  1 files\nartifact://browser  0 files"
    );
    assert_eq!(
        entries,
        &vec![
            ("artifact://artifacts/".to_owned(), paths.artifacts()),
            ("artifact://widgets/".to_owned(), paths.widgets()),
            ("artifact://sketches/".to_owned(), paths.sketches()),
            ("artifact://images/".to_owned(), paths.images()),
            ("artifact://outputs/".to_owned(), paths.outputs()),
            ("artifact://jobs/".to_owned(), paths.jobs()),
            ("artifact://browser/".to_owned(), paths.browser()),
        ]
    );

    let jobs = store.resolve_uri("artifact://jobs").unwrap();
    let ResourceBacking::Namespace { listing, entries } = &jobs.backing else {
        panic!("artifact://jobs 必须是命名空间：{:?}", jobs.backing);
    };
    assert!(
        listing.starts_with("artifact://jobs/job_1.log  6 B  "),
        "{listing}"
    );
    assert!(!listing.contains(".hidden.log"), "{listing}");
    assert_eq!(
        entries,
        &vec![("artifact://jobs/".to_owned(), paths.jobs())]
    );
}

/// 目录为空或不存在时列表必须自解释，而不是留一片空白。
#[test]
fn empty_artifact_namespace_reports_itself() {
    let root = tempfile::tempdir().unwrap();
    let paths = test_paths(root.path());
    let store = ArtifactStore::new(paths.clone());
    let empty = store.resolve_uri("artifact://artifacts").unwrap();
    let ResourceBacking::Namespace { listing, .. } = &empty.backing else {
        panic!("artifact://artifacts 必须是命名空间");
    };
    assert_eq!(listing, "(empty namespace)");
}

#[test]
fn completion_exposes_only_registered_schemes_and_normalizes_local_prefix() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.jobs()).expect("jobs 目录");
    fs::write(paths.jobs().join("job_1.log"), "alpha\n").expect("job 日志");
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let root_candidates = ResourceRouter::complete(&context, "//", None).expect("根候选");
    assert!(
        !root_candidates
            .iter()
            .any(|candidate| candidate.uri == "proc://")
    );
    assert!(root_candidates.len() <= 20);
    let local = ResourceRouter::complete(&context, "local:/", None).expect("local 前缀");
    assert!(local.iter().any(|candidate| candidate.uri == "local://"));
    let artifacts = ResourceRouter::complete(&context, "artifact://", None).expect("artifact 前缀");
    assert!(
        artifacts
            .iter()
            .any(|candidate| candidate.uri == "artifact://jobs/")
    );
    assert!(
        artifacts
            .iter()
            .any(|candidate| candidate.uri == "artifact://artifacts/")
    );
    assert!(
        artifacts
            .iter()
            .any(|candidate| candidate.uri == "artifact://jobs/job_1.log")
    );
    let history = ResourceRouter::complete(&context, "history://", None).expect("history 前缀");
    assert!(
        history
            .iter()
            .any(|candidate| candidate.uri == "history://transcript" && candidate.kind == "history")
    );

    // 普通 `//` 保留所有协议入口；菜单（kind="session"）只探测面向用户的计划与交付物，
    // 不暴露 history:// 以及 jobs/outputs/browser 等内部副产物。
    let session_uris = || {
        ResourceRouter::complete(&context, "//", Some("session"))
            .unwrap()
            .into_iter()
            .map(|candidate| candidate.uri)
            .collect::<Vec<_>>()
    };
    fs::create_dir_all(paths.plans()).unwrap();
    fs::write(paths.plans().join("note.txt"), "不是计划").unwrap();
    // 仅有内部 jobs 日志与 transcript 时，会话菜单不出现任何入口。
    fs::write(&paths.transcript, "{}\n").unwrap();
    assert!(session_uris().is_empty());

    // 写入用户交付物与计划后才暴露对应入口。
    fs::create_dir_all(paths.artifacts()).unwrap();
    fs::write(
        paths.artifacts().join("report.md"),
        "# 架构调研报告\n正文\n",
    )
    .unwrap();
    fs::write(paths.plans().join("plan.md"), "# 改造计划\n").unwrap();
    assert_eq!(session_uris(), ["artifact://", "local://"]);

    let user_artifacts =
        ResourceRouter::complete(&context, "artifact://", Some("user")).expect("用户交付物补全");
    assert_eq!(user_artifacts.len(), 1);
    assert_eq!(user_artifacts[0].uri, "artifact://artifacts/report.md");
    assert_eq!(user_artifacts[0].label, "架构调研报告");
    assert_eq!(user_artifacts[0].kind, "artifact");

    let plans = ResourceRouter::complete(&context, "local://", None).expect("计划补全");
    assert_eq!(plans.len(), 1);
    assert_eq!(plans[0].uri, "local://plan.md");
    assert_eq!(plans[0].label, "改造计划");
    assert_eq!(plans[0].kind, "local");
}

/// 根 URI 直接列出内容：模型不抄 id、不猜形状，一次 read 就看到全部候选。
#[test]
fn local_root_lists_plans_and_plan_uri_resolves() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.plans()).expect("plans 目录");
    fs::write(paths.plans().join("plan_1.md"), "# plan\n").expect("计划");
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let listing = ResourceRouter::resolve_context(&context, ResourceScheme::Local, "local://")
        .expect("local 根")
        .expect("local 是资源");
    let ResourceBacking::Namespace { listing, entries } = &listing.backing else {
        panic!("local:// 必须是命名空间：{:?}", listing.backing);
    };
    assert!(listing.starts_with("local://plan_1.md  7 B  "), "{listing}");
    assert_eq!(entries, &vec![("local://".to_owned(), paths.plans())]);

    let file =
        ResourceRouter::resolve_context(&context, ResourceScheme::Local, "local://plan_1.md")
            .expect("计划 URI")
            .expect("计划是资源");
    assert_eq!(
        file.backing,
        ResourceBacking::File(paths.plans().join("plan_1.md").canonicalize().unwrap())
    );

    let wrong = ResourceRouter::resolve_context(
        &context,
        ResourceScheme::Local,
        "local://ses_1/plans/plan_1.md",
    )
    .unwrap_err();
    assert_eq!(wrong.code, "E_LOCAL_URI");
    assert!(
        wrong.message.contains("local://<id>.md"),
        "{}",
        wrong.message
    );
}

#[test]
fn history_root_lists_transcript_and_compaction_segments() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.compaction()).expect("compaction 目录");
    fs::write(&paths.transcript, "{}\n").expect("transcript");
    fs::write(paths.compaction().join("INDEX.md"), "# index\n").expect("索引");
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let history = ResourceRouter::resolve_context(&context, ResourceScheme::History, "history://")
        .expect("history 根")
        .expect("history 是资源");
    let ResourceBacking::Namespace { listing, entries } = &history.backing else {
        panic!("history:// 必须是命名空间：{:?}", history.backing);
    };
    assert!(
        listing.starts_with("history://transcript  3 B  "),
        "{listing}"
    );
    assert!(
        listing.contains("history://compaction/INDEX.md  8 B  "),
        "{listing}"
    );
    assert_eq!(
        entries,
        &vec![("history://compaction/".to_owned(), paths.compaction())]
    );

    let transcript =
        ResourceRouter::resolve_context(&context, ResourceScheme::History, "history://raw")
            .expect("transcript URI")
            .expect("transcript 是资源");
    assert_eq!(
        transcript.backing,
        ResourceBacking::File(paths.transcript.canonicalize().unwrap())
    );

    let wrong = ResourceRouter::resolve_context(
        &context,
        ResourceScheme::History,
        "history://ses_1/transcript",
    )
    .unwrap_err();
    assert_eq!(wrong.code, "E_HISTORY_URI");
    assert!(
        wrong.message.contains("history://transcript"),
        "{}",
        wrong.message
    );
}

#[test]
fn history_source_denials_block_decoding_but_keep_namespaces() {
    use crate::sandbox::{SandboxGrants, SandboxPolicy};
    use moc_protocol::SessionPermission;

    let root = tempfile::tempdir().expect("临时目录");
    let mut paths = test_paths(root.path());
    paths.transcript = root.path().join("transcript.jsonl.zst");
    fs::write(
        &paths.transcript,
        crate::session::log::compress_frame(b"{\"a\":1}\n").unwrap(),
    )
    .unwrap();
    fs::create_dir_all(paths.compaction()).unwrap();
    fs::write(paths.compaction().join("INDEX.md"), "索引").unwrap();
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);
    let mut config = crate::ResolvedConfig::load(&crate::CoreConfig {
        home: root.path().join("home"),
        cwd: root.path().to_owned(),
        ..Default::default()
    })
    .unwrap()
    .sandbox;
    config.deny_read_paths = vec![paths.transcript.clone()];
    let policy = SandboxPolicy::new(
        SessionPermission::Workspace,
        root.path().to_owned(),
        &config,
        &SandboxGrants::default(),
        &SandboxGrants::default(),
        None,
    );
    for uri in ["history://transcript", "history://%74ranscript"] {
        assert_eq!(
            resolve_history(&context, uri, &policy).unwrap_err().code,
            "E_SANDBOX_DENIED"
        );
    }
    assert!(!crate::session::log::history_view_path(&paths).exists());
    assert!(resolve_history(&context, "history://", &policy).is_ok());
    assert!(resolve_history(&context, "history://compaction/INDEX.md", &policy).is_ok());
    assert_eq!(
        resolve_history(&context, "history://transcript/invalid", &policy)
            .unwrap_err()
            .code,
        "E_HISTORY_URI"
    );
    assert!(
        resolve_history(
            &context,
            "history://transcript",
            &SandboxPolicy::full(root.path().to_owned())
        )
        .is_ok()
    );
}

#[test]
fn compressed_history_transcript_is_decoded_into_a_mirror() {
    let root = tempfile::tempdir().expect("临时目录");
    let mut paths = test_paths(root.path());
    paths.transcript = root.path().join("transcript.jsonl.zst");
    let mut bytes = crate::session::log::compress_frame(b"{\"a\":1}\n").expect("压缩第一帧");
    bytes.extend(crate::session::log::compress_frame(b"{\"a\":2}\n").expect("压缩第二帧"));
    fs::write(&paths.transcript, bytes).expect("压缩 transcript");
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let transcript =
        ResourceRouter::resolve_context(&context, ResourceScheme::History, "history://raw")
            .expect("transcript URI")
            .expect("transcript 是资源");
    let ResourceBacking::File(mirror) = transcript.backing else {
        panic!("transcript 资源必须可读取");
    };
    assert_eq!(
        fs::read_to_string(&mirror).expect("读取镜像"),
        "{\"a\":1}\n{\"a\":2}\n",
        "压缩会话对外暴露完整解码后的日志"
    );
}

/// `resource/list`：根列出资源命名空间，各 scheme 展开成一层条目。
#[test]
fn list_exposes_namespaces_as_structured_entries() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.plans()).expect("plans 目录");
    fs::create_dir_all(paths.jobs()).expect("jobs 目录");
    fs::write(paths.plans().join("plan_1.md"), "# plan\n").expect("计划");
    fs::write(paths.plans().join("note.txt"), "x\n").expect("非 md 不列");
    fs::write(paths.jobs().join("job_1.log"), "alpha\n").expect("job 日志");
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let root_listing = list(&context, "").expect("根列举");
    let uris: Vec<_> = root_listing
        .entries
        .iter()
        .map(|entry| (entry.uri.as_str(), entry.is_dir))
        .collect();
    assert_eq!(
        uris,
        [
            ("local://", true),
            ("artifact://artifacts", true),
            ("artifact://widgets", true),
            ("artifact://sketches", true),
            ("artifact://images", true),
            ("artifact://outputs", true),
            ("artifact://jobs", true),
            ("artifact://browser", true),
            ("history://", true),
            ("skill://", true),
            ("tool://", true),
        ]
    );
    assert!(!root_listing.truncated);

    let local = list(&context, "local://").expect("local 列举");
    assert_eq!(local.entries.len(), 1);
    assert_eq!(local.entries[0].uri, "local://plan_1.md");
    assert!(!local.entries[0].is_dir);
    assert_eq!(local.entries[0].size, Some(7));

    let jobs = list(&context, "artifact://jobs").expect("jobs 列举");
    assert_eq!(jobs.entries.len(), 1);
    assert_eq!(jobs.entries[0].uri, "artifact://jobs/job_1.log");
    assert_eq!(jobs.entries[0].size, Some(6));

    assert_eq!(
        list(&context, "local://plan_1.md").unwrap_err().code,
        "E_LOCAL_URI",
        "文件 URI 不是命名空间"
    );
}

#[test]
fn widget_artifact_write_enforces_safe_filename_and_preserves_read_only_uris() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());

    // 正常写入：自动创建 <sidecar>/widgets 并返回规范物理路径与 URI。
    let resolved = ResourceRouter::resolve_write(&paths, "artifact://widgets/logo-lab.html", true)
        .expect("合法 widget URI")
        .expect("属于内部资源");
    assert_eq!(resolved.uri, "artifact://widgets/logo-lab.html");
    assert!(
        resolved
            .path
            .starts_with(paths.widgets().canonicalize().unwrap())
    );
    fs::write(&resolved.path, "<div>v1</div>\n").unwrap();

    // 已存在文件可供 edit 定位，且与 resolve_uri 落到同一规范路径。
    let existing = ResourceRouter::resolve_write(&paths, "artifact://widgets/logo-lab.html", false)
        .expect("已存在 widget")
        .expect("内部资源");
    assert_eq!(existing.path, resolved.path);
    assert_eq!(
        ArtifactStore::new(paths.clone())
            .resolve_uri("artifact://widgets/logo-lab.html")
            .unwrap()
            .backing,
        ResourceBacking::File(resolved.path.clone())
    );

    // 面向用户的 artifact://artifacts/<name> 同样可写/可编辑，支持任意单层安全 ASCII 文本文件名。
    let report =
        ResourceRouter::resolve_write(&paths, "artifact://artifacts/research-report.md", true)
            .expect("合法用户工件 URI")
            .expect("属于内部资源");
    assert_eq!(report.uri, "artifact://artifacts/research-report.md");
    assert!(
        report
            .path
            .starts_with(paths.artifacts().canonicalize().unwrap())
    );
    fs::write(&report.path, "# Report\n").unwrap();
    let existing_report =
        ResourceRouter::resolve_write(&paths, "artifact://artifacts/research-report.md", false)
            .expect("已存在用户工件")
            .expect("内部资源");
    assert_eq!(existing_report.path, report.path);
    assert!(is_user_artifact_uri(
        "artifact://artifacts/research-report.md"
    ));
    assert!(!is_user_artifact_uri("artifact://outputs/out.txt"));
    assert!(!is_user_artifact_uri("artifact://widgets/logo-lab.html"));
    assert!(!is_user_artifact_uri("src/report.md"));

    // 矢量画板 artifact://sketches/<name>.json 可写/可编辑且在 Ask/Plan 下放行。
    let sketch = ResourceRouter::resolve_write(&paths, "artifact://sketches/auth-v1.json", true)
        .expect("合法 sketch URI")
        .expect("内部资源");
    assert_eq!(sketch.uri, "artifact://sketches/auth-v1.json");
    assert!(
        sketch
            .path
            .starts_with(paths.sketches().canonicalize().unwrap())
    );
    fs::write(&sketch.path, "{\"title\":\"Auth Flow\"}\n").unwrap();
    assert!(is_sketch_artifact_uri("artifact://sketches/auth-v1.json"));
    assert!(!is_sketch_artifact_uri("artifact://widgets/logo-lab.html"));

    // 非法文件名、子目录与路径穿越一律拒绝。
    for bad in [
        "artifact://widgets/.hidden.html",
        "artifact://widgets/demo.js",
        "artifact://widgets/a..b.html",
        "artifact://widgets/sub/demo.html",
        "artifact://widgets/space name.html",
        "artifact://widgets/.html",
        "artifact://sketches/.hidden.json",
        "artifact://sketches/demo.txt",
        "artifact://sketches/a..b.json",
        "artifact://sketches/sub/demo.json",
        "artifact://sketches/.json",
        "artifact://artifacts/.hidden.md",
        "artifact://artifacts/-lead.md",
        "artifact://artifacts/report.",
        "artifact://artifacts/a..b.md",
        "artifact://artifacts/sub/report.md",
        "artifact://artifacts/space name.md",
    ] {
        assert!(
            ResourceRouter::resolve_write(&paths, bad, true).is_err(),
            "应拒绝非法可写 URI: {bad}"
        );
    }

    // 其余内部 URI 继续严格保持只读。
    for readonly in [
        "artifact://jobs/job_1.log",
        "artifact://outputs/out.txt",
        "artifact://browser/shot.png",
        "local://plan_1.md",
        "skill://demo/SKILL.md",
        "history://transcript",
    ] {
        let err = ResourceRouter::resolve_write(&paths, readonly, true).unwrap_err();
        assert_eq!(err.code, "E_URI_READ_ONLY", "{readonly} 必须保持只读");
    }

    // 普通工作区路径返回 Ok(None)。
    assert!(
        ResourceRouter::resolve_write(&paths, "src/index.html", true)
            .unwrap()
            .is_none()
    );
}

#[test]
fn browser_artifact_is_shared_between_root_and_descendant_sessions() {
    let root = tempfile::tempdir().expect("临时目录");
    let bucket = root.path().join("-workspace");
    let root_sidecar = bucket.join("ses_root000001");
    let child_sidecar = root_sidecar.join("ses_browser001");
    let grandchild_sidecar = child_sidecar.join("ses_nested0001");

    let root_paths = SessionPaths::new(bucket.join("1_ses_root000001.jsonl"), root_sidecar.clone());
    let child_paths = SessionPaths::new(
        root_sidecar.join("2_ses_browser001.jsonl"),
        child_sidecar.clone(),
    );
    let grandchild_paths = SessionPaths::new(
        child_sidecar.join("3_ses_nested0001.jsonl"),
        grandchild_sidecar,
    );

    assert_eq!(root_paths.browser(), root_sidecar.join("browser"));
    assert_eq!(child_paths.browser(), root_paths.browser());
    assert_eq!(grandchild_paths.browser(), root_paths.browser());

    fs::create_dir_all(child_paths.browser()).expect("browser 目录");
    let shot = child_paths.browser().join("shot_1_1.png");
    fs::write(&shot, b"\x89PNG\r\n\x1a\n").expect("写入截图");
    let canonical = shot.canonicalize().unwrap();

    let child_store = ArtifactStore::new(child_paths.clone());
    let root_store = ArtifactStore::new(root_paths.clone());
    let uri = child_store.uri_for_path(&shot).expect("生成 URI");
    assert_eq!(uri, "artifact://browser/shot_1_1.png");
    assert_eq!(
        child_store.resolve_uri(&uri).unwrap().backing,
        ResourceBacking::File(canonical.clone())
    );
    assert_eq!(
        root_store.resolve_uri(&uri).unwrap().backing,
        ResourceBacking::File(canonical)
    );

    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let root_ctx = context_of(&root_paths, root.path(), &skills, &sessions);
    let child_ctx = context_of(&child_paths, root.path(), &skills, &sessions);
    assert_eq!(
        list(&root_ctx, "artifact://browser").unwrap().entries[0].uri,
        uri
    );
    assert_eq!(
        ResourceRouter::inspect(&root_ctx, &uri)
            .expect("父会话可检验截图 URI")
            .label,
        "shot_1_1.png"
    );
    assert_eq!(
        ResourceRouter::inspect(&child_ctx, &uri)
            .expect("子会话可检验截图 URI")
            .label,
        "shot_1_1.png"
    );
    assert!(
        ResourceRouter::complete(&root_ctx, "artifact://", None)
            .unwrap()
            .iter()
            .any(|candidate| candidate.uri == "artifact://browser/")
    );
}

#[test]
fn list_skill_expands_base_dir_one_level() {
    let root = tempfile::tempdir().expect("临时目录");
    let skill_dir = root.path().join("demo");
    fs::create_dir_all(skill_dir.join("refs")).expect("refs 目录");
    fs::write(skill_dir.join("SKILL.md"), "x").expect("SKILL.md");
    fs::write(skill_dir.join("refs").join("a.md"), "a").expect("资源");
    fs::write(skill_dir.join(".hidden"), "h").expect("隐藏文件不列");
    let paths = test_paths(root.path());
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let mut skills = SkillIndex::empty();
    skills.insert_builtin(crate::skills::SkillMeta {
        name: "demo".into(),
        description: "演示技能".into(),
        when_to_use: None,
        globs: Vec::new(),
        model_invocable: true,
        base_dir: skill_dir.clone(),
        source: "test".into(),
    });
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let skill_root = list(&context, "skill://").expect("skill 根");
    assert_eq!(skill_root.entries.len(), 1);
    assert_eq!(skill_root.entries[0].uri, "skill://demo");
    assert!(skill_root.entries[0].is_dir);
    assert_eq!(
        skill_root.entries[0].description.as_deref(),
        Some("演示技能")
    );

    let listing = list(&context, "skill://demo").expect("技能一层");
    let uris: Vec<_> = listing
        .entries
        .iter()
        .map(|entry| (entry.uri.as_str(), entry.is_dir))
        .collect();
    assert_eq!(
        uris,
        [
            ("skill://demo/refs", true),
            ("skill://demo/SKILL.md", false),
        ]
    );

    let sub = list(&context, "skill://demo/refs").expect("子目录");
    assert_eq!(sub.entries.len(), 1);
    assert_eq!(sub.entries[0].uri, "skill://demo/refs/a.md");
    assert!(!sub.entries[0].is_dir);

    assert_eq!(
        list(&context, "skill://demo/.hidden").unwrap_err().code,
        "E_SKILL_PATH"
    );
    assert_eq!(
        list(&context, "skill://missing").unwrap_err().code,
        "E_SKILL_NOT_FOUND"
    );
}

/// `resource/read`：经 ResourceRouter 把 URI 解析成文件后读内容；
/// 命名空间不可读。
#[test]
fn read_plan_file_through_router() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.plans()).expect("plans 目录");
    fs::write(paths.plans().join("plan_1.md"), "# plan\n").expect("计划");
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let resolved = ResourceRouter::resolve(&context, "local://plan_1.md").expect("解析计划");
    let ResourceBacking::File(path) = &resolved.backing else {
        panic!("local://plan_1.md 必须是文件：{:?}", resolved.backing);
    };
    let read = crate::fs::read_path(path, None).expect("读计划");
    assert!(!read.binary);
    assert_eq!(read.content.as_deref(), Some("# plan\n"));

    let namespace = ResourceRouter::resolve(&context, "local://").expect("解析命名空间");
    assert!(matches!(
        namespace.backing,
        ResourceBacking::Namespace { .. }
    ));
    assert_eq!(
        ResourceRouter::resolve(&context, "proc://1")
            .unwrap_err()
            .code,
        "E_URI_INVALID"
    );
}

/// 列表超过上限时只给计数：正文保持有界，模型仍知道还有多少条。
#[test]
fn namespace_listing_truncates_and_counts_the_rest() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.jobs()).expect("jobs 目录");
    for index in 0..25 {
        fs::write(paths.jobs().join(format!("job_{index}.log")), "x").expect("job 日志");
    }
    let store = ArtifactStore::new(paths.clone());
    let jobs = store.resolve_uri("artifact://jobs").expect("jobs 命名空间");
    let ResourceBacking::Namespace { listing, .. } = &jobs.backing else {
        panic!("artifact://jobs 必须是命名空间");
    };
    assert_eq!(listing.lines().count(), 21, "{listing}");
    assert!(listing.ends_with("[… 5 more]"), "{listing}");
}

/// 名字猜错时错误里必须带上可用名字：模型一次改对，不再逐个试错。
#[test]
fn unknown_skill_error_lists_known_names() {
    let root = tempfile::tempdir().expect("临时目录");
    let cwd = root.path().join("repo");
    let home = root.path().join("home");
    fs::create_dir_all(cwd.join(".agents/skills/demo")).expect("skill 目录");
    fs::write(
        cwd.join(".agents/skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: demo skill\n---\nbody",
    )
    .expect("skill 正文");
    let skills =
        crate::skills::discovery::discover_index(&cwd, &home, Some(&home), &Default::default());
    let paths = test_paths(root.path());
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let context = context_of(&paths, &cwd, &skills, &sessions);

    let error = ResourceRouter::resolve_context(
        &context,
        ResourceScheme::Skill,
        "skill://missing/SKILL.md",
    )
    .unwrap_err();
    assert_eq!(error.code, "E_SKILL_NOT_FOUND");
    assert!(
        error.message.contains("skill://<name>/SKILL.md") && error.message.contains("demo"),
        "{}",
        error.message
    );

    let root_listing = ResourceRouter::resolve_context(&context, ResourceScheme::Skill, "skill://")
        .expect("skill 根")
        .expect("skill 是资源");
    let ResourceBacking::Namespace { listing, entries } = &root_listing.backing else {
        panic!("skill:// 必须是命名空间：{:?}", root_listing.backing);
    };
    assert_eq!(listing, "skill://demo  demo skill");
    assert_eq!(
        entries,
        &vec![(
            "skill://demo/".to_owned(),
            cwd.join(".agents/skills/demo").canonicalize().unwrap()
        )]
    );

    let skill = ResourceRouter::resolve_context(&context, ResourceScheme::Skill, "skill://demo")
        .expect("skill URI")
        .expect("skill 是资源");
    assert_eq!(
        skill.backing,
        ResourceBacking::File(
            cwd.join(".agents/skills/demo/SKILL.md")
                .canonicalize()
                .unwrap()
        )
    );
}

#[test]
fn resource_uri_predicate_covers_registered_schemes_only() {
    for uri in [
        "artifact://jobs/job.log",
        "skill://demo/SKILL.md",
        "local://plan_1.md",
        "history://transcript",
    ] {
        assert!(is_resource_uri(uri), "{uri}");
    }
    for path in ["plain://dir/file", "/tmp/report://draft", "src/main.rs", ""] {
        assert!(!is_resource_uri(path), "{path}");
    }
}

#[test]
fn write_rejects_native_resources() {
    for input in [
        "skill://demo",
        "artifact://jobs/a.log",
        "local://plan_1.md",
        "history://transcript",
    ] {
        assert_eq!(
            ResourceRouter::write(input).unwrap_err().code,
            "E_URI_READ_ONLY",
            "{input}"
        );
    }
}

#[test]
fn local_paths_with_scheme_separators_are_not_resource_uris() {
    for path in ["plain://dir/file", "/tmp/report://draft", "unknown://value"] {
        assert!(ResourceRouter::write(path).is_ok(), "{path}");
        assert!(!is_resource_uri(path), "{path}");
    }
}

/// `@` 前缀走工作区文件补全：子序列模糊匹配、尊重 .gitignore、目录候选以 `/` 收尾。
#[test]
fn at_prefix_completes_workspace_files_and_skips_ignored() {
    let root = tempfile::tempdir().expect("临时目录");
    let paths = test_paths(root.path());
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    fs::create_dir_all(root.path().join("src")).expect("src 目录");
    // .gitignore 只在 git 仓库内生效（ignore::WalkBuilder 的 require_git 默认）。
    fs::create_dir_all(root.path().join(".git")).expect(".git 目录");
    fs::write(root.path().join("src").join("main.rs"), "fn main() {}\n").expect("main.rs");
    fs::write(root.path().join("notes.txt"), "hi\n").expect("notes.txt");
    fs::create_dir_all(root.path().join("crates")).expect("crates 目录");
    fs::write(root.path().join(".gitignore"), "secret.txt\n").expect(".gitignore");
    fs::write(root.path().join("secret.txt"), "s\n").expect("secret.txt");
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let all = ResourceRouter::complete(&context, "@", None).expect("@ 候选");
    let uris = all.iter().map(|c| c.uri.as_str()).collect::<Vec<_>>();
    assert!(uris.contains(&"@src/"), "{uris:?}");
    assert!(uris.contains(&"@src/main.rs"), "{uris:?}");
    assert!(uris.contains(&"@notes.txt"), "{uris:?}");
    assert!(!uris.iter().any(|uri| uri.contains("secret")), "{uris:?}");
    let dir = all.iter().find(|c| c.uri == "@src/").expect("目录候选");
    assert_eq!(dir.kind, "dir");
    assert!(!dir.append_space, "目录候选不加空格以便续打");
    let file = all
        .iter()
        .find(|c| c.uri == "@notes.txt")
        .expect("文件候选");
    assert_eq!(file.kind, "file");
    assert!(file.append_space);

    let fuzzy = ResourceRouter::complete(&context, "@smr", None).expect("模糊候选");
    assert_eq!(fuzzy[0].uri, "@src/main.rs", "{fuzzy:?}");
    // 文件名连续命中优先于目录名零散命中；高亮下标落在 basename 上。
    let suffix = ResourceRouter::complete(&context, "@rs", None).expect("后缀候选");
    assert_eq!(suffix[0].uri, "@src/main.rs", "{suffix:?}");
    assert_eq!(suffix[0].matches, [9, 10]);
    let dirs = ResourceRouter::complete(&context, "@", Some("dir")).expect("目录候选");
    assert!(
        dirs.iter().all(|c| c.kind == "dir") && !dirs.is_empty(),
        "{dirs:?}"
    );

    // `@@` 是字面转义，不补全。
    let escaped = ResourceRouter::complete(&context, "@@", None).expect("转义候选");
    assert!(escaped.is_empty(), "{escaped:?}");
}

/// 输入框引用校验：存在的 `@` 路径与具体资源有效，缺失路径、`@@` 转义与命名空间根无效。
#[test]
fn inspect_accepts_concrete_references_only() {
    let root = tempfile::tempdir().unwrap();
    let paths = test_paths(root.path());
    let cwd = root.path().join("repo");
    fs::create_dir_all(cwd.join("src")).unwrap();
    fs::write(cwd.join("src/main.rs"), "fn main() {}").unwrap();
    fs::create_dir_all(paths.plans()).unwrap();
    fs::write(paths.plans().join("plan.md"), "# 改造计划\n").unwrap();
    fs::write(paths.plans().join("plain.md"), "无标题正文\n").unwrap();
    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, &cwd, &skills, &sessions);

    let file = ResourceRouter::inspect(&context, "@src/main.rs").unwrap();
    assert_eq!((file.kind, file.label.as_str()), ("file", "main.rs"));
    let dir = ResourceRouter::inspect(&context, "@src/").unwrap();
    assert_eq!((dir.kind, dir.label.as_str()), ("dir", "src"));
    let plan = ResourceRouter::inspect(&context, "local://plan.md").unwrap();
    assert_eq!((plan.kind, plan.label.as_str()), ("local", "改造计划"));
    let plain_plan = ResourceRouter::inspect(&context, "local://plain.md").unwrap();
    assert_eq!(
        (plain_plan.kind, plain_plan.label.as_str()),
        ("local", "plain.md")
    );
    let history = ResourceRouter::inspect(&context, "history://transcript").unwrap();
    assert_eq!(
        (history.kind, history.label.as_str()),
        ("history", "Transcript index")
    );
    for invalid in [
        "@missing.rs",
        "@@src",
        "local://",
        "local://gone.md",
        "skill://none",
        "history://nope",
    ] {
        assert!(
            ResourceRouter::inspect(&context, invalid).is_none(),
            "{invalid}"
        );
    }
}

/// 面向用户的工件列举自动从文件头提取自然语言标题，过程日志等目录不做嗅探。
#[test]
fn list_extracts_natural_language_titles_for_user_facing_artifacts() {
    let root = tempfile::tempdir().unwrap();
    let paths = test_paths(root.path());
    fs::create_dir_all(paths.artifacts()).unwrap();
    fs::create_dir_all(paths.widgets()).unwrap();
    fs::create_dir_all(paths.plans()).unwrap();
    fs::create_dir_all(paths.jobs()).unwrap();

    fs::write(
        paths.artifacts().join("frontmatter.md"),
        "---\ntitle: \"架构评审总结\"\n---\n# 忽略正文标题\n",
    )
    .unwrap();
    fs::write(
        paths.artifacts().join("heading.md"),
        "```md\n# 代码块里的伪标题\n```\n\n# 状态栏 **重构** 与 `[API](https://example.com)` #\n",
    )
    .unwrap();
    fs::write(
        paths.artifacts().join("chart.svg"),
        "<svg aria-label=\"性能对比图\"><rect /></svg>",
    )
    .unwrap();
    fs::write(
        paths.artifacts().join("metrics.json"),
        format!(
            "{{\"title\": \"基准测试汇总\", \"payload\": \"{}\"}}",
            "x".repeat(5000)
        ),
    )
    .unwrap();
    fs::write(
        paths.artifacts().join("raw.png"),
        [0x89, b'P', b'N', b'G', 0, 1],
    )
    .unwrap();
    fs::write(
        paths.widgets().join("session-status-layouts.html"),
        "<!doctype html><html><head><title>会话状态栏 &amp; 布局对比</title></head><body><h1>忽略</h1></body></html>",
    )
    .unwrap();
    fs::write(
        paths.widgets().join("h1-only.html"),
        "<div><h1><span>实时</span>监控面板</h1></div>",
    )
    .unwrap();
    fs::write(paths.plans().join("plan_1.md"), "# 认证模块改造计划\n").unwrap();
    fs::write(paths.jobs().join("job_1.log"), "# not extracted\n").unwrap();

    let sessions = SessionTable::new(root.path().join("sessions"), false);
    let skills = SkillIndex::empty();
    let context = context_of(&paths, root.path(), &skills, &sessions);

    let artifacts = list(&context, "artifact://artifacts").unwrap();
    let art_titles: std::collections::HashMap<_, _> = artifacts
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.title.as_deref()))
        .collect();
    assert_eq!(
        art_titles.get("frontmatter.md"),
        Some(&Some("架构评审总结"))
    );
    assert_eq!(
        art_titles.get("heading.md"),
        Some(&Some("状态栏 重构 与 API"))
    );
    assert_eq!(art_titles.get("chart.svg"), Some(&Some("性能对比图")));
    assert_eq!(art_titles.get("metrics.json"), Some(&Some("基准测试汇总")));
    assert_eq!(art_titles.get("raw.png"), Some(&None));

    let widgets = list(&context, "artifact://widgets").unwrap();
    let widget_titles: std::collections::HashMap<_, _> = widgets
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.title.as_deref()))
        .collect();
    assert_eq!(
        widget_titles.get("session-status-layouts.html"),
        Some(&Some("会话状态栏 & 布局对比"))
    );
    assert_eq!(
        widget_titles.get("h1-only.html"),
        Some(&Some("实时监控面板"))
    );

    let local = list(&context, "local://").unwrap();
    assert_eq!(local.entries[0].title.as_deref(), Some("认证模块改造计划"));

    let jobs = list(&context, "artifact://jobs").unwrap();
    assert_eq!(jobs.entries[0].title, None);
}
