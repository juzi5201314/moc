use moc_core::{
    CoreConfig, ResolvedConfig,
    config::{discovery, editor},
};
use moc_protocol::{ConfigScope, FieldKind};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

fn workspace() -> (tempfile::TempDir, CoreConfig) {
    let root = tempfile::tempdir().unwrap();
    let boot = CoreConfig {
        home: root.path().join("home"),
        cwd: root.path().join("project"),
        // .agents 用户级约定挂到隔离目录，不扫宿主机的 ~/.agents。
        user_home: Some(root.path().join("userhome")),
        ..Default::default()
    };
    std::fs::create_dir_all(&boot.home).unwrap();
    std::fs::create_dir_all(&boot.cwd).unwrap();
    (root, boot)
}

#[test]
fn first_configuration_keeps_model_selection_separate_from_roles() {
    let (_root, boot) = workspace();
    let empty = ResolvedConfig::load(&boot).unwrap();
    assert!(empty.require_last_model().is_err());
    let view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
    let document = json!({"models":{"roles":{"default":"p/demo:high"}},
        "providers":{"p":{"api":"openai_chat","base_url":"http://127.0.0.1:1", "models":{"demo":{"reasoning":true,"max_output_tokens":190000,"context_window":200000}}}}});
    let resolved = editor::save(
        &boot,
        ConfigScope::Global,
        &boot.cwd,
        document,
        &view.revision,
    )
    .unwrap();
    assert_eq!(resolved.roles.explore, "inherit");
    assert!(resolved.last_model().unwrap().is_none());
    assert_eq!(
        resolved.resolve_model("p/demo:high").unwrap().selector,
        "p/demo:high"
    );
    assert_eq!(moc_core::compact::threshold(&resolved, 200000), 170000);
    assert_eq!(
        resolved
            .resolve_model("p/demo:high")
            .unwrap()
            .llm
            .timeout_secs,
        None
    );
    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(boot.home.join("config.toml")).unwrap()).unwrap();
    assert!(
        saved.get("tools").is_none(),
        "没有编辑的默认项不能被固化到用户文件"
    );
}

#[test]
fn project_mcp_json_is_opt_in() {
    let (_root, boot) = workspace();
    std::fs::write(
        boot.cwd.join(".mcp.json"),
        r#"{"mcpServers":{"project":{"command":"echo","args":["hi"]}}}"#,
    )
    .unwrap();
    let resolved = ResolvedConfig::load(&boot)
        .unwrap()
        .for_project(&boot.cwd)
        .unwrap();
    assert!(!resolved.mcp.project_config, "项目级 MCP 配置默认关闭");
    assert!(
        resolved.mcp_servers().unwrap().is_empty(),
        "默认不得启动项目 .mcp.json 里的命令"
    );
    std::fs::write(
        boot.home.join("config.toml"),
        "[mcp]\nproject_config=true\n",
    )
    .unwrap();
    let resolved = ResolvedConfig::load(&boot)
        .unwrap()
        .for_project(&boot.cwd)
        .unwrap();
    let servers = resolved.mcp_servers().unwrap();
    assert_eq!(servers.len(), 1, "显式开启后才加载项目配置");
    assert_eq!(servers[0].name, "project");
}

#[test]
fn defaults_section_is_a_directive_and_may_be_empty() {
    let (_root, boot) = workspace();
    std::fs::write(
        boot.home.join("config.toml"),
        "[defaults]\n[models.roles]\ndefault='p/m'\n[providers.p]\napi='openai_chat'\n\
         base_url='http://127.0.0.1:1'\n[providers.p.models.m]\nreasoning=true\n",
    )
    .unwrap();
    let loaded = ResolvedConfig::load(&boot);
    assert!(
        loaded.is_ok(),
        "空的 [defaults] 表与没有 defaults 段等价：{:?}",
        loaded.err()
    );
    assert!(editor::inspect(&boot, ConfigScope::Global, &boot.cwd).is_ok());
    std::fs::write(
        boot.home.join("config.toml"),
        "[defaults.models.m]\ncontext_window=123456\n[models.roles]\ndefault='p/m'\n\
         [providers.p]\napi='openai_chat'\nbase_url='http://127.0.0.1:1'\n\
         [providers.p.models.m]\nreasoning=true\n",
    )
    .unwrap();
    let resolved = ResolvedConfig::load(&boot).unwrap();
    let models = resolved.available_models();
    assert_eq!(models.len(), 1);
    assert_eq!(
        models[0].context_window, 123456,
        "defaults.models 应给匹配的模型补缺省字段"
    );
    std::fs::write(boot.home.join("config.toml"), "[defaults]\nmodels = 3\n").unwrap();
    assert!(
        ResolvedConfig::load(&boot).is_err(),
        "defaults.models 不是表时仍要报错"
    );
}

#[test]
fn deprecated_retention_keys_load_from_global_cli_and_enabled_project() {
    for layer in ["global", "cli", "project"] {
        let (root, mut boot) = workspace();
        let legacy = "[session.retention]\narchive_after_days=1\nretain_newest_global=2\n\
                      retain_newest_per_workspace=3\nenabled=false\nartifacts_days=7\nlogs_days=9\n";
        match layer {
            "global" => std::fs::write(boot.home.join("config.toml"), legacy).unwrap(),
            "cli" => {
                let overlay = root.path().join("cli.toml");
                std::fs::write(&overlay, legacy).unwrap();
                boot.overlays.push(overlay);
            }
            "project" => {
                std::fs::write(boot.home.join("config.toml"), "").unwrap();
                std::fs::create_dir_all(boot.cwd.join(".moc")).unwrap();
                std::fs::write(boot.cwd.join(".moc/config.toml"), legacy).unwrap();
            }
            _ => unreachable!(),
        }
        let loaded = ResolvedConfig::load(&boot);
        assert!(loaded.is_ok(), "{layer} 旧配置可加载：{:?}", loaded.err());
        let resolved = loaded.unwrap().for_project(&boot.cwd).unwrap();
        assert!(!resolved.session.retention.enabled, "{layer}");
        assert_eq!(resolved.session.retention.artifacts_days, 7, "{layer}");
        assert_eq!(resolved.session.retention.logs_days, 9, "{layer}");
    }
}

#[test]
fn deprecated_retention_keys_are_hidden_and_editor_save_migrates_them() {
    for scope in [ConfigScope::Global, ConfigScope::Project] {
        let (root, mut boot) = workspace();
        let legacy = "[session.retention]\narchive_after_days=1\nretain_newest_global=2\n\
                      retain_newest_per_workspace=3\nartifacts_days=7\nlogs_days=9\n";
        std::fs::write(boot.home.join("config.toml"), legacy).unwrap();
        std::fs::create_dir_all(boot.cwd.join(".moc")).unwrap();
        std::fs::write(boot.cwd.join(".moc/config.toml"), legacy).unwrap();
        let overlay = root.path().join("cli.toml");
        std::fs::write(&overlay, legacy).unwrap();
        boot.overlays.push(overlay);
        let view = editor::inspect(&boot, scope, &boot.cwd).unwrap();
        for key in [
            "archive_after_days",
            "retain_newest_global",
            "retain_newest_per_workspace",
        ] {
            assert!(
                !view
                    .fields
                    .iter()
                    .any(|field| field.path == ["session", "retention", key]),
                "旧键 {key} 不应作为有效设置暴露"
            );
            for document in [
                &view.document,
                &view.effective,
                &view.inherited,
                &view.defaults,
            ] {
                assert!(document["session"]["retention"].get(key).is_none());
            }
        }
        assert!(
            view.fields
                .iter()
                .any(|field| field.path == ["session", "retention", "artifacts_days"])
        );
        let document = json!({"session":{"retention":{
            "archive_after_days":1,"retain_newest_global":2,
            "retain_newest_per_workspace":3,"artifacts_days":7,"logs_days":9
        }}});
        editor::save(&boot, scope, &boot.cwd, document, &view.revision).unwrap();
        let target = match scope {
            ConfigScope::Global => boot.home.join("config.toml"),
            ConfigScope::Project => boot.cwd.join(".moc/config.toml"),
        };
        let saved: toml::Value = toml::from_str(&std::fs::read_to_string(target).unwrap()).unwrap();
        let retention = saved["session"]["retention"].as_table().unwrap();
        assert_eq!(retention.len(), 2, "只保存仍有效的显式覆盖项");
        assert_eq!(retention["artifacts_days"].as_integer(), Some(7));
        assert_eq!(retention["logs_days"].as_integer(), Some(9));
        assert!(
            ResolvedConfig::load(&boot)
                .unwrap()
                .for_project(&boot.cwd)
                .is_ok()
        );
    }
}

#[test]
fn retention_migration_still_rejects_unknown_keys_when_loading_and_saving() {
    let legacy = "[session.retention]\narchive_after_days=1\nretain_newest_global=2\n\
                  retain_newest_per_workspace=3\nunknown_retention_key=4\n";
    for layer in ["global", "cli", "project"] {
        let (root, mut boot) = workspace();
        match layer {
            "global" => std::fs::write(boot.home.join("config.toml"), legacy).unwrap(),
            "cli" => {
                let overlay = root.path().join("cli.toml");
                std::fs::write(&overlay, legacy).unwrap();
                boot.overlays.push(overlay);
            }
            "project" => {
                std::fs::write(boot.home.join("config.toml"), "").unwrap();
                std::fs::create_dir_all(boot.cwd.join(".moc")).unwrap();
                std::fs::write(boot.cwd.join(".moc/config.toml"), legacy).unwrap();
            }
            _ => unreachable!(),
        }
        let loaded = ResolvedConfig::load(&boot).and_then(|config| config.for_project(&boot.cwd));
        let Err(error) = loaded else {
            panic!("{layer} 未知配置键必须拒绝");
        };
        assert!(
            error.to_string().contains("unknown_retention_key"),
            "{error}"
        );
    }
    for scope in [ConfigScope::Global, ConfigScope::Project] {
        let (_root, boot) = workspace();
        let view = editor::inspect(&boot, scope, &boot.cwd).unwrap();
        let Err(error) = editor::save(
            &boot,
            scope,
            &boot.cwd,
            json!({"session":{"retention":{
                "archive_after_days":1,"retain_newest_global":2,
                "retain_newest_per_workspace":3,"unknown_retention_key":4
            }}}),
            &view.revision,
        ) else {
            panic!("保存未知配置键必须拒绝，即便项目配置尚未启用");
        };
        assert!(
            error.to_string().contains("unknown_retention_key"),
            "{error}"
        );
        let target = match scope {
            ConfigScope::Global => boot.home.join("config.toml"),
            ConfigScope::Project => boot.cwd.join(".moc/config.toml"),
        };
        assert!(!target.exists(), "校验失败不得写入配置");
    }
}

#[test]
fn project_config_always_overrides_global() {
    let (_root, boot) = workspace();
    std::fs::create_dir_all(boot.cwd.join(".moc")).unwrap();
    std::fs::write(
        boot.cwd.join(".moc/config.toml"),
        "[tools.job]\nmax_running=9\n",
    )
    .unwrap();
    std::fs::write(
        boot.home.join("config.toml"),
        "[tools.job]\nmax_running=3\n",
    )
    .unwrap();
    let resolved = ResolvedConfig::load(&boot)
        .unwrap()
        .for_project(&boot.cwd)
        .unwrap();
    assert_eq!(
        resolved.tools.job.max_running, 9,
        "项目配置始终覆盖全局配置"
    );
}

#[test]
fn plugin_config_patch_round_trips_and_preserves_orphans() {
    let (_root, boot) = workspace();
    let path = boot.home.join("config.toml");
    std::fs::write(
        &path,
        "[tools.job]\nmax_running=3\n[plugins.orphan]\nlegacy=42\n",
    )
    .unwrap();
    editor::patch_plugin(&boot, &path, "demo", "enabled", Some(json!(true))).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("legacy = 42"));
    assert!(text.contains("enabled = true"));
    editor::patch_plugin(&boot, &path, "demo", "enabled", None).unwrap();
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("enabled = true")
    );
}

#[test]
fn malformed_plugin_value_does_not_break_core_configuration() {
    let (_root, boot) = workspace();
    std::fs::write(
        boot.home.join("config.toml"),
        "[tools.job]\nmax_running=3\n[plugins.bad]\nconfig=42\n",
    )
    .unwrap();
    let resolved = ResolvedConfig::load(&boot).unwrap();
    assert_eq!(resolved.tools.job.max_running, 3);
    assert_eq!(
        resolved.plugins.plugin_value("bad").unwrap()["config"].as_integer(),
        Some(42)
    );
}

#[test]
fn stale_editor_cannot_overwrite_another_writer() {
    let (_root, boot) = workspace();
    let view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
    let changed = "[tools.job]\nmax_running=3\n";
    std::fs::write(boot.home.join("config.toml"), changed).unwrap();
    let result = editor::save(
        &boot,
        ConfigScope::Global,
        &boot.cwd,
        json!({"tools":{"job":{"max_running":7}}}),
        &view.revision,
    );
    assert!(result.is_err());
    assert_eq!(
        std::fs::read_to_string(boot.home.join("config.toml")).unwrap(),
        changed
    );
}

#[tokio::test]
async fn anthropic_discovery_uses_auth_and_follows_opaque_ids() {
    let server = MockServer::builder().start().await;
    Mock::given(method("GET")).and(path("/v1/models")).and(header("x-api-key","test-key"))
        .and(header("anthropic-version","2023-06-01"))
        .respond_with(|request:&wiremock::Request|{
            if request.url.query_pairs().any(|(key,_)|key=="after_id"){
                ResponseTemplate::new(200).set_body_json(json!({"data":[{"id":"b/slash.model","display_name":"模型 B"}],"has_more":false}))
            }else{ResponseTemplate::new(200).set_body_json(json!({"data":[{"id":"a.1"}],"last_id":"a.1","has_more":true}))}
        }).expect(2).mount(&server).await;
    let models = discovery::models(
        "demo",
        json!({"api":"anthropic_messages","base_url":server.uri(),"api_key":"test-key"}),
        &Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a.1", "b/slash.model"]
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests[1]
            .url
            .query_pairs()
            .find(|(key, _)| key == "after_id")
            .unwrap()
            .1,
        "a.1"
    );
}

#[test]
fn method_defaults_to_moc_and_switches_through_the_editor() {
    let (_root, boot) = workspace();
    std::fs::write(
        boot.home.join("config.toml"),
        "[models.roles]\ndefault='p/demo'\nexplore='p/demo'\nplan='p/demo'\n\
         [providers.p]\napi='openai_chat'\nbase_url='http://127.0.0.1:1'\n\
         [providers.p.models.demo]\n",
    )
    .unwrap();
    let resolved = ResolvedConfig::load(&boot).unwrap();
    assert_eq!(
        resolved.compaction.method,
        moc_core::config::CompactionMethod::Moc,
        "默认仍是 moc 自有 soft 实现"
    );

    let view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
    let field = view
        .fields
        .iter()
        .find(|field| field.path == ["compaction", "method"])
        .expect("设置目录出现 method");
    let FieldKind::Choice(options) = &field.kind else {
        panic!("method 应为候选列表");
    };
    for (method, expected) in [
        ("moc", moc_core::config::CompactionMethod::Moc),
        ("grok_build", moc_core::config::CompactionMethod::GrokBuild),
        ("eocc", moc_core::config::CompactionMethod::Eocc),
    ] {
        assert!(options.iter().any(|option| option.value == method));
        let revision = editor::inspect(&boot, ConfigScope::Global, &boot.cwd)
            .unwrap()
            .revision;
        let resolved = editor::save(
            &boot,
            ConfigScope::Global,
            &boot.cwd,
            json!({"compaction": {"method": method}}),
            &revision,
        )
        .unwrap();
        assert_eq!(resolved.compaction.method, expected);
        let saved: toml::Value =
            toml::from_str(&std::fs::read_to_string(boot.home.join("config.toml")).unwrap())
                .unwrap();
        assert_eq!(saved["compaction"]["method"].as_str(), Some(method));
    }
}

#[test]
fn unknown_method_is_rejected() {
    let (_root, boot) = workspace();
    std::fs::write(
        boot.home.join("config.toml"),
        "[models.roles]\ndefault='p/demo'\nexplore='p/demo'\nplan='p/demo'\n\
         [providers.p]\napi='openai_chat'\nbase_url='http://127.0.0.1:1'\n\
         [providers.p.models.demo]\n[compaction]\nmethod = \"caveman\"\n",
    )
    .unwrap();
    let Err(error) = ResolvedConfig::load(&boot) else {
        panic!("未知的 soft 实现必须报错");
    };
    assert!(error.to_string().contains("method"), "{error}");
}

#[test]
fn web_fetch_fields_are_in_tool_tab_and_round_trip() {
    moc_core::i18n::init("zh");
    let (_root, boot) = workspace();
    let view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
    let web_fetch_field = |name: &str| {
        view.fields.iter().find(|field| {
            field.path.len() == 2 && field.path[0] == "web_fetch" && field.path[1] == name
        })
    };
    let enabled = web_fetch_field("enabled").expect("enabled 字段出现在设置目录");
    assert_eq!(enabled.tab, "Tools");
    assert_eq!(enabled.label, "Enable");
    let max_bytes = web_fetch_field("max_bytes").expect("max_bytes 字段出现在设置目录");
    assert_eq!(max_bytes.tab, "Tools");
    assert_eq!(max_bytes.label, "Response Byte Cap");
    let resolved = editor::save(
        &boot,
        ConfigScope::Global,
        &boot.cwd,
        json!({"web_fetch": {"max_bytes": 1024}}),
        &view.revision,
    )
    .unwrap();
    assert_eq!(resolved.web_fetch.max_bytes, 1024);
    let saved: toml::Value =
        toml::from_str(&std::fs::read_to_string(boot.home.join("config.toml")).unwrap()).unwrap();
    assert_eq!(saved["web_fetch"]["max_bytes"].as_integer(), Some(1024));
}

#[test]
fn bash_hard_timeout_defaults_to_ten_minutes_and_round_trips() {
    let (_root, boot) = workspace();
    let view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
    let field = view
        .fields
        .iter()
        .find(|field| field.path == ["tools", "bash", "monitored_timeout_secs"])
        .expect("硬超时应出现在 TUI 和 WebUI 共用的配置目录");
    assert_eq!(field.tab, "Tools");
    assert_eq!(field.label, "Default Hard Timeout (s)");
    assert!(field.description.contains("600"));
    assert!(matches!(field.kind, FieldKind::Integer));
    assert_eq!(
        view.defaults["tools"]["bash"]["monitored_timeout_secs"],
        600
    );
    assert_eq!(
        view.effective["tools"]["bash"]["monitored_timeout_secs"],
        600
    );

    let resolved = editor::save(
        &boot,
        ConfigScope::Global,
        &boot.cwd,
        json!({"tools": {"bash": {"monitored_timeout_secs": 240}}}),
        &view.revision,
    )
    .unwrap();
    assert_eq!(resolved.tools.bash.monitored_timeout_secs, 240);
    let view = editor::inspect(&boot, ConfigScope::Project, &boot.cwd).unwrap();
    assert_eq!(
        view.inherited["tools"]["bash"]["monitored_timeout_secs"],
        240
    );
}

#[tokio::test]
async fn executable_fields_are_static_and_discovered_shells_round_trip() {
    let (_root, boot) = workspace();
    let view = editor::inspect(&boot, ConfigScope::Global, &boot.cwd).unwrap();
    for path in [
        ["tools", "bash", "shell"],
        ["tools", "browser", "executable"],
    ] {
        let field = view.fields.iter().find(|field| field.path == path).unwrap();
        let FieldKind::Choice(options) = &field.kind else {
            panic!("{path:?} 应为 Choice");
        };
        assert_eq!(options.len(), 1, "字段目录不附带宿主机探测结果");
        assert_eq!(options[0].value, "auto");
    }
    let detected = moc_core::shell::detect().expect("测试环境必须有可用 shell");
    let detected_path = detected.program.display().to_string();
    assert!(
        !moc_core::shell::available().is_empty(),
        "应列出至少一个环境探测到的 shell"
    );

    let ok_probe = moc_core::shell::probe(&detected_path).await;
    assert!(ok_probe.ok, "探测真实 shell 应通过：{}", ok_probe.message);

    let bad_probe = moc_core::shell::probe("/nonexistent/moc-missing-shell").await;
    assert!(!bad_probe.ok, "不存在的 shell 路径必须失败");

    let resolved = editor::save(
        &boot,
        ConfigScope::Global,
        &boot.cwd,
        json!({"tools": {"bash": {"shell": detected_path}}}),
        &view.revision,
    )
    .unwrap();
    assert_eq!(resolved.tools.bash.shell, detected_path);

    let bad_revision = editor::inspect(&boot, ConfigScope::Global, &boot.cwd)
        .unwrap()
        .revision;
    assert!(
        editor::save(
            &boot,
            ConfigScope::Global,
            &boot.cwd,
            json!({"tools": {"bash": {"shell": "/bin/bash\nrm -rf /"}}}),
            &bad_revision,
        )
        .is_err(),
        "含换行控制字符的 shell 配置必须拒绝保存"
    );
}
