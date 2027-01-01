use std::fs;

use super::*;

mod protocol_switch;

fn core_config(home: &Path, cwd: &Path, overlays: Vec<PathBuf>) -> CoreConfig {
    CoreConfig {
        home: home.to_owned(),
        cwd: cwd.to_owned(),
        user_home: Some(home.join("userhome")),
        overlays,
        session_dir: None,
        client: moc_llm::Client::new(),
        ptc_worker: None,
    }
}

fn provider_config(api_key: &str) -> String {
    format!(
        "[models.roles]\ndefault='p/model:high'\nexplore='p/model:low'\nplan='p/model:max'\n[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid/v1'\napi_key='{api_key}'\n[providers.p.models.model]\nreasoning=true\ninput=['text','image']\n"
    )
}

#[test]
fn network_is_global_and_overrides_are_resolved_before_inheritance() {
    use moc_network::Route;
    use moc_protocol::ConfigScope;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join(".moc");
    let project = root.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(project.join(".moc")).unwrap();
    fs::write(
        home.join("config.toml"),
        "[network]\ndefault='direct'\nbash='system'\nupdate='socks5h://localhost:1080'\n",
    )
    .unwrap();
    let overlay = root.path().join("override.toml");
    fs::write(
        &overlay,
        "[network]\ndefault='http://localhost:8888'\nmcp='direct'\n",
    )
    .unwrap();
    let boot = core_config(&home, &project, vec![overlay]);
    let global = ResolvedConfig::load(&boot).unwrap();
    assert_eq!(
        global.network.models,
        Route::parse("http://localhost:8888", "").unwrap()
    );
    assert_eq!(global.network.web_fetch, global.network.default);
    assert_eq!(global.network.bash, Route::default());
    assert_eq!(global.network.mcp, Route::direct());
    assert_eq!(network::update_route(&home).unwrap(), global.network.update);
    assert_eq!(
        global.for_project(root.path()).unwrap().network,
        global.network
    );
    let view = editor::inspect(&boot, ConfigScope::Global, root.path()).unwrap();
    assert!(
        view.fields
            .iter()
            .any(|field| field.path == ["network", "default"])
    );
    let project_view = editor::inspect(&boot, ConfigScope::Project, &project).unwrap();
    assert!(
        !project_view
            .fields
            .iter()
            .any(|field| field.path[0] == "network")
    );
    assert!(
        editor::save(
            &boot,
            ConfigScope::Project,
            &project,
            serde_json::json!({"network":{"default":"direct"}}),
            &project_view.revision
        )
        .is_err()
    );
    fs::write(
        project.join(".moc/config.toml"),
        "[network]\nmcp='system'\n",
    )
    .unwrap();
    assert!(global.for_project(&project).is_err());
}

#[test]
fn network_rejects_invalid_settings_without_printing_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let config = core_config(dir.path(), dir.path(), vec![]);
    for setting in [
        "default='inherit'",
        "bash='http://user:private@host:80'",
        "mcp='http://proxy/path'",
        "no_proxy=['10.0.0.0/33']",
        "no_proxy=['https://example.org']",
    ] {
        fs::write(
            dir.path().join("config.toml"),
            format!("[network]\n{setting}\n"),
        )
        .unwrap();
        let error = ResolvedConfig::load(&config)
            .err()
            .expect("必须拒绝非法代理配置");
        assert!(!error.to_string().contains("private"));
    }
}

#[test]
fn sandbox_defaults_to_workspace_and_respects_explicit_modes() {
    use moc_protocol::ConfigScope;

    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    fs::create_dir_all(project.join(".moc")).unwrap();
    let boot = core_config(root.path(), &project, vec![]);
    let global = ResolvedConfig::load(&boot).unwrap();
    let view = editor::inspect(&boot, ConfigScope::Global, &project).unwrap();
    assert_eq!(view.defaults["sandbox"]["default_mode"], "workspace");
    assert_eq!(view.defaults["sandbox"]["external_network"], true);
    let fields = moc_shared::catalog::fields(&view.defaults);
    assert!(fields.windows(2).any(|pair| {
        pair[0].path == ["sandbox", "network"] && pair[1].path == ["sandbox", "external_network"]
    }));
    assert_eq!(
        global.sandbox.shell_network(),
        crate::sandbox::ShellNetwork::Open
    );
    assert_eq!(
        SandboxConfig::default().default_mode,
        SessionPermission::Workspace
    );
    assert_eq!(global.sandbox.default_mode, SessionPermission::Workspace);

    fs::write(
        root.path().join("config.toml"),
        "[sandbox]\ndefault_mode='full'\n",
    )
    .unwrap();
    let global = ResolvedConfig::load(&boot).unwrap();
    let inherited = global.for_project(&project).unwrap();
    assert_eq!(inherited.sandbox.default_mode, SessionPermission::Full);
    // 项目旧配置要迁移成显式工作区，而不是删除后继承全局 Full。
    let config = project.join(".moc/config.toml");
    let legacy = "[sandbox]\ndefault_mode='landlock'\n";
    fs::write(&config, legacy).unwrap();
    let view = editor::inspect(&boot, ConfigScope::Project, &project).unwrap();
    assert_eq!(view.document["sandbox"]["default_mode"], "workspace");
    assert_eq!(fs::read_to_string(&config).unwrap(), legacy);
    fs::write(
        project.join(".moc/config.toml"),
        "[sandbox]\ndefault_mode='workspace_only'\nexternal_network=false\n",
    )
    .unwrap();
    let local = global.for_project(&project).unwrap();
    assert_eq!(local.sandbox.default_mode, SessionPermission::WorkspaceOnly);
    assert_eq!(
        local.sandbox.shell_network(),
        crate::sandbox::ShellNetwork::Loopback
    );
}

#[test]
fn yolo_is_a_user_preference_not_a_project_sandbox_mode() {
    let config = SandboxConfig {
        default_mode: SessionPermission::Yolo,
        ..SandboxConfig::default()
    };
    assert!(resolve_sandbox(&config).is_err());
}

#[test]
fn bash_defaults_match_lifecycle_contract_after_project_merge() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    fs::create_dir_all(project.join(".moc")).unwrap();
    fs::write(dir.path().join("config.toml"), provider_config("literal")).unwrap();
    let global = ResolvedConfig::load(&core_config(dir.path(), &project, vec![])).unwrap();
    let inherited = global.for_project(&project).unwrap();
    assert!(!inherited.tools.bash.explicit_deny_patterns);
    let defaults = moc_bash_guard::default_deny_patterns();
    assert_eq!(inherited.tools.bash.deny_patterns, defaults);

    // 即使用户逐字复制默认列表，沙盒内也要应用用户明确要求的全部规则。
    let patterns = toml::Value::try_from(&defaults).unwrap();
    fs::write(
        project.join(".moc/config.toml"),
        format!("[tools.bash]\ndeny_patterns = {patterns}\n"),
    )
    .unwrap();
    let explicit = global.for_project(&project).unwrap();
    assert!(explicit.tools.bash.explicit_deny_patterns);
    assert_eq!(explicit.tools.bash.deny_patterns, defaults);
}

#[test]
fn sandbox_paths_are_expanded_and_allow_paths_must_exist() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    let extra = dir.path().join("extra");
    fs::create_dir_all(&home).expect("创建 home");
    fs::create_dir_all(&cwd).expect("创建 cwd");
    fs::create_dir_all(&extra).expect("创建 extra");
    let config_path = home.join("config.toml");
    fs::write(
            &config_path,
            format!(
                "{}\n[sandbox]\ndefault_mode='workspace_only'\nnetwork=false\non_denied='deny'\nextra_read_paths=[{:?}]\ndeny_read_paths=['/definitely-not-existing']\n",
                provider_config("literal"),
                extra.display().to_string()
            ),
        )
        .expect("写配置");
    let config = ResolvedConfig::load(&core_config(&home, &cwd, vec![])).expect("沙盒配置可解析");
    assert_eq!(
        config.sandbox.default_mode,
        SessionPermission::WorkspaceOnly
    );
    assert!(!config.sandbox.network);
    assert_eq!(
        config.sandbox.shell_network(),
        crate::sandbox::ShellNetwork::Off
    );
    assert_eq!(config.sandbox.on_denied, OnDenied::Deny);
    assert_eq!(
        config.sandbox.extra_read_paths,
        vec![extra.canonicalize().unwrap()]
    );
    assert_eq!(
        config.sandbox.deny_read_paths,
        vec![PathBuf::from("/definitely-not-existing")]
    );

    fs::write(
        &config_path,
        format!(
            "{}\n[sandbox]\nextra_read_paths=['relative/path']\n",
            provider_config("literal")
        ),
    )
    .expect("写相对路径配置");
    assert!(ResolvedConfig::load(&core_config(&home, &cwd, vec![])).is_err());

    fs::write(
        &config_path,
        format!(
            "{}\n[sandbox]\nextra_read_paths=['/definitely/not/existing']\n",
            provider_config("literal")
        ),
    )
    .expect("写不存在路径配置");
    assert!(ResolvedConfig::load(&core_config(&home, &cwd, vec![])).is_err());
}

#[test]
fn deny_paths_cannot_cover_the_workspace() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    fs::create_dir_all(&home).expect("创建 home");
    fs::create_dir_all(&cwd).expect("创建 cwd");
    let config_path = home.join("config.toml");
    for denied in [cwd.clone(), dir.path().to_path_buf()] {
        fs::write(
            &config_path,
            format!(
                "{}\n[sandbox]\ndeny_write_paths=[{:?}]\n",
                provider_config("literal"),
                denied.display().to_string()
            ),
        )
        .expect("写配置");
        assert!(
            ResolvedConfig::load(&core_config(&home, &cwd, vec![])).is_err(),
            "deny 路径 {denied:?} 覆盖工作区时必须报错"
        );
    }
}

#[test]
fn merges_global_project_and_cli_tables_in_precedence_order() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    let overlay = dir.path().join("cli.toml");
    fs::create_dir_all(&home).expect("创建 home");
    fs::create_dir_all(project.join(".moc")).expect("创建项目配置目录");
    fs::write(
            home.join("config.toml"),
            format!(
                "{}\n[sandbox]\nnetwork=false\non_denied=\"deny\"\n[tools.read]\ndefault_limit=400\nmax_bytes=40000\n",
                provider_config("literal")
            ),
        )
        .expect("写全局配置");
    fs::write(
        project.join(".moc/config.toml"),
        "[tools.read]\ndefault_limit=600\nline_max_bytes=12345\n\n[sandbox]\nnetwork=true\n",
    )
    .expect("写项目配置");
    fs::write(
        &overlay,
        "[tools.read]\ndefault_limit=700\nmax_bytes=8192\n\n[sandbox]\nallow_unsandboxed=false\n",
    )
    .expect("写 CLI 覆盖层");

    let config = ResolvedConfig::load(&core_config(&home, &project, vec![overlay]))
        .expect("全局与 CLI 配置可解析")
        .for_project(&project)
        .expect("项目配置可合并");

    assert!(config.sandbox.network);
    assert_eq!(config.sandbox.on_denied, OnDenied::Deny);
    assert!(!config.sandbox.allow_unsandboxed);
    // 项目配置覆盖全局、CLI 覆盖层再覆盖项目：三层的值都能看出来。
    assert_eq!(config.tools.read.default_limit, 700);
    assert_eq!(config.tools.read.line_max_bytes, 12345);
    assert_eq!(config.tools.read.max_bytes, 8192);
    assert_eq!(
        config
            .require_last_model()
            .expect("default 模型")
            .thinking_level,
        ThinkingLevel::High
    );
    assert!(config.resolve_model("plan").is_err());
}

#[test]
fn resolves_literal_environment_and_command_secrets_without_leaking_them() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    let (home_variable, home_secret) = std::env::var("HOME")
        .map(|value| ("HOME", value))
        .or_else(|_| std::env::var("USERPROFILE").map(|value| ("USERPROFILE", value)))
        .expect("测试环境提供用户主目录变量");
    let environment_secret = format!("env:{home_variable}");
    for (secret, expected) in [
        ("literal-token", "literal-token".to_owned()),
        (environment_secret.as_str(), home_secret),
        ("!echo command-token", "command-token".to_owned()),
    ] {
        fs::write(home.join("config.toml"), provider_config(secret)).expect("写配置");
        let config =
            ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).expect("密钥可解析");
        let model = config.require_last_model().expect("模型可解析");
        assert_eq!(model.llm.auth, moc_llm::Auth::Bearer(expected.clone()));
        assert!(!format!("{:?}", model.llm.auth).contains(&expected));
    }
}

/// 插件配置的 0 值必须拒绝：它会让「永远超时」「永远加载失败」变成静默行为。
#[test]
fn rejects_zero_plugin_limits_and_unknown_plugin_keys() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    let base = provider_config("k");
    fs::write(
        home.join("config.toml"),
        format!("{base}\n[plugins]\ncall_timeout_ms=0\n"),
    )
    .expect("写配置");
    let error = match ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())) {
        Ok(_) => panic!("0 超时必须报错"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("call_timeout_ms"), "{error}");

    fs::write(
        home.join("config.toml"),
        format!("{base}\n[plugins]\nmax_plugns=3\n"),
    )
    .expect("写配置");
    assert!(
        ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).is_err(),
        "未知字段必须报错"
    );

    // 默认值：全开、64 MiB、5 秒、4k 提示词预算。
    fs::write(home.join("config.toml"), &base).expect("写配置");
    let config =
        ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).expect("默认可用");
    assert!(config.plugins.enabled && config.plugins.project && config.plugins.user);
    assert_eq!(config.plugins.memory_limit_bytes, 64 * 1024 * 1024);
    assert_eq!(config.plugins.call_timeout_ms, 5000);
    assert_eq!(config.plugins.max_prompt_chars, 4000);
}

#[test]
fn rejects_unknown_levels_missing_environment_and_invalid_toml() {
    assert!("Ultra".parse::<ThinkingLevel>().is_err());
    assert!("x:y".parse::<ThinkingLevel>().is_err());
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    fs::write(
        home.join("config.toml"),
        provider_config("env:MOC_TEST_MISSING_KEY_7261"),
    )
    .expect("写配置");
    assert!(ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).is_err());
    fs::write(home.join("config.toml"), "[providers.p\ninvalid").expect("写非法 TOML");
    assert!(ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).is_err());
}

/// Fusion 双模型配置：lead 是带推理的 model，sidekick 是普通 model2。
fn fusion_provider_config(roles: &str, fusion: &str) -> String {
    format!(
        "[models.roles]\n{roles}\nexplore='inherit'\nplan='inherit'\n{fusion}\
             [providers.p]\napi='openai_chat'\nbase_url='https://example.invalid/v1'\napi_key='k'\n\
             [providers.p.models.model]\nreasoning=true\ninput=['text','image']\n\
             [providers.p.models.model2]\nreasoning=false\n"
    )
}

fn load_fusion_config(home: &Path, cwd: &Path, source: &str) -> ResolvedConfig {
    fs::create_dir_all(home).expect("创建 home");
    fs::write(home.join("config.toml"), source).expect("写配置");
    ResolvedConfig::load(&core_config(home, cwd, vec![])).expect("配置可解析")
}

#[test]
fn fusion_selector_canonicalizes_both_sides_and_exposes_the_pair() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    let config = load_fusion_config(
        &home,
        &cwd,
        &fusion_provider_config(
            "default='p/model:high'",
            "[models.fusion]\nlead='p/model'\nsidekick='p/model2'\n",
        ),
    );
    // 显式写法两侧各自规范化，等级补全。
    let model = config
        .resolve_model("fusion:p/model:high+p/model2")
        .expect("显式 Fusion 可解析");
    assert_eq!(model.selector, "fusion:p/model:high+p/model2:off");
    assert_eq!(model.display_name, "Fusion");
    let fusion = model.fusion.as_ref().expect("Fusion 组合");
    assert_eq!(fusion.lead, "p/model:high");
    assert_eq!(fusion.sidekick, "p/model2:off");
    assert_eq!(model.actual_selector(), "p/model:high");
    // 普通模型 actual_selector 即自身。
    let plain = config.require_last_model().expect("普通模型");
    assert!(plain.fusion.is_none());
    assert_eq!(plain.actual_selector(), "p/model:high");
    // 别名展开 [models.fusion]，等级按模型默认补全。
    let alias = config.resolve_model("fusion").expect("别名可解析");
    assert_eq!(alias.selector, "fusion:p/model:low+p/model2:off");
    assert_eq!(alias.actual_selector(), "p/model:low");
    assert!(crate::config::model::is_fusion_selector(&alias.selector));
    // 角色映射后同样走 Fusion 语法。
    let dir = tempfile::tempdir().expect("临时目录");
    let config = load_fusion_config(
        &dir.path().join("home"),
        &dir.path().join("work"),
        &fusion_provider_config(
            "default='fusion'",
            "[models.fusion]\nlead='p/model'\nsidekick='p/model2'\n",
        ),
    );
    assert!(
        config
            .require_last_model()
            .expect("default=fusion 可解析")
            .fusion
            .is_some()
    );
}

#[test]
fn fusion_alias_and_nested_or_half_configured_pairs_are_rejected() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    // 未配置 [models.fusion] 时别名明确报错。
    let config = load_fusion_config(&home, &cwd, &provider_config("literal"));
    let Err(error) = config.resolve_model("fusion") else {
        panic!("别名未配置必须报错");
    };
    assert!(
        error.to_string().contains("尚未配置 Fusion 组合"),
        "{error}"
    );
    // 任一侧仍是 Fusion 选择器：拒绝嵌套。
    for selector in ["fusion:fusion+p/model", "fusion:p/model+fusion:a/b"] {
        let Err(error) = config.resolve_model(selector) else {
            panic!("嵌套 Fusion 必须报错");
        };
        assert!(error.to_string().contains("不能嵌套 Fusion"), "{error}");
    }
    // [models.fusion] 只配一侧：合法且视为未配置，但非空侧必须可解析。
    fs::write(
        home.join("config.toml"),
        fusion_provider_config("default='p/model'", "[models.fusion]\nlead='p/model'\n"),
    )
    .expect("写半配置");
    let config = ResolvedConfig::load(&core_config(&home, &cwd, vec![])).expect("半配置可加载");
    let Err(error) = config.resolve_model("fusion") else {
        panic!("半配置下别名仍按未配置报错");
    };
    assert!(
        error.to_string().contains("尚未配置 Fusion 组合"),
        "{error}"
    );
    fs::write(
        home.join("config.toml"),
        fusion_provider_config("default='p/model'", "[models.fusion]\nsidekick='p/nope'\n"),
    )
    .expect("写坏配置");
    let Err(error) = ResolvedConfig::load(&core_config(&home, &cwd, vec![])) else {
        panic!("非空侧不可解析必须报错");
    };
    assert!(
        error.to_string().contains("models.fusion.sidekick"),
        "{error}"
    );
    // 别名不能生成一个按第一个加号切开后已不再指向原模型的 selector。
    fs::write(
        home.join("config.toml"),
        fusion_provider_config(
            "default='p/model'",
            "[models.fusion]\nlead='p/model+'\nsidekick='p/model2'\n",
        ),
    )
    .unwrap();
    let Err(error) = ResolvedConfig::load(&core_config(&home, &cwd, vec![])) else {
        panic!("无法往返的组合必须报错");
    };
    assert!(error.to_string().contains("Fusion 分隔符"), "{error}");
}

#[test]
fn model_runtime_merges_provider_wildcard_and_explicit_fields() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        r#"
[defaults.models."slow*"]
timeout_secs = 70
retry.max_attempts = 4
retry.jitter = false

[providers.p]
api = "openai_responses"
base_url = "https://example.invalid"
max_concurrency = 6
timeout_secs = 12
cache = "long"
retry.initial_backoff_secs = 2
retry.max_backoff_secs = 40

[providers.p.models.fast]
[providers.p.models.slow]
max_concurrency = 2
cache = "off"
retry.max_backoff_secs = 15
compat.extra_body.prompt_cache_key = "test"

[providers.p.models.image]
image_gen = true
cache = "long"
"#,
    )
    .unwrap();
    let boot = core_config(&home, dir.path(), vec![]);
    let config = ResolvedConfig::load(&boot).unwrap();
    let slow = config.resolve_model("p/slow").unwrap();
    let fast = config.resolve_model("p/fast").unwrap();
    assert_eq!(slow.max_concurrency, 6);
    assert_eq!(slow.model_max_concurrency, 2);
    assert_eq!(slow.rate_key(), fast.rate_key());
    assert_eq!(slow.llm.timeout_secs, Some(70.0));
    assert_eq!(slow.llm.retry.max_attempts, 4);
    assert_eq!(slow.llm.retry.initial_backoff_secs, 2.0);
    assert_eq!(slow.llm.retry.max_backoff_secs, 15.0);
    assert!(!slow.llm.retry.jitter);
    assert_eq!(slow.cache, model::CachePolicy::Off);
    assert!(!slow.llm.extra_body.contains_key("prompt_cache_key"));
    assert!(!slow.llm.extra_body.contains_key("prompt_cache_retention"));
    assert_eq!(fast.llm.extra_body["prompt_cache_retention"], "24h");
    assert_eq!(fast.model_max_concurrency, 0);
    assert_eq!(fast.llm.timeout_secs, Some(12.0));
    assert_eq!(fast.llm.retry.max_attempts, 10);
    let image = config.resolve_image_model("p/image").unwrap();
    assert!(!image.llm.extra_body.contains_key("prompt_cache_retention"));
    let view = editor::inspect(&boot, moc_protocol::ConfigScope::Global, dir.path()).unwrap();
    let models = &view.effective["providers"]["p"]["models"];
    assert_eq!(models["fast"]["cache"], "long");
    assert_eq!(models["slow"]["retry"]["initial_backoff_secs"], 2);
    assert_eq!(models["slow"]["retry"]["max_attempts"], 4);
    assert_eq!(models["fast"]["max_concurrency"], 0);
    assert!(view.document["providers"]["p"]["models"]["fast"]["cache"].is_null());
}

#[tokio::test(start_paused = true)]
async fn model_concurrency_shares_total_but_isolates_backoff_and_recovery() {
    use crate::concurrency::{ProviderGate, RequestPriority};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        r#"
        [providers.p]
        api = "openai_chat"
        base_url = "https://example.invalid"
        rate_limit_scope = "model"
        max_concurrency = 2
        [providers.p.models."a/b"]
        max_concurrency = 1
        [providers.p.models.c]
    "#,
    )
    .unwrap();
    let config = ResolvedConfig::load(&core_config(&home, dir.path(), vec![])).unwrap();
    let slow = config.resolve_model("p/a/b:high").unwrap();
    let low = config.resolve_model("p/a/b:low").unwrap();
    let fast = config.resolve_model("p/c").unwrap();
    assert_eq!(slow.rate_key(), low.rate_key());
    assert_ne!(slow.rate_key(), fast.rate_key());
    let gate = Arc::new(ProviderGate::default());
    let cancel = CancellationToken::new();
    let acquire =
        |model| gate.acquire_model(model, RequestPriority::Subagent, 0, &cancel, None, |_| {});
    let mut a = acquire(&slow).await.unwrap();
    let mut queued_a = Box::pin(acquire(&low));
    assert!(futures_util::poll!(&mut queued_a).is_pending());
    // 模型 A 还在排队，B 仍能使用第二个供应商名额。
    let mut b = Box::pin(acquire(&fast));
    let std::task::Poll::Ready(Some(b)) = futures_util::poll!(&mut b) else {
        panic!("B 应立即获准");
    };
    let mut queued_b = Box::pin(acquire(&fast));
    assert!(futures_util::poll!(&mut queued_b).is_pending());
    a.report_rate_limit(Some(Duration::from_secs(5)), Duration::ZERO);
    drop(a);
    let std::task::Poll::Ready(Some(mut b2)) = futures_util::poll!(&mut queued_b) else {
        panic!("A 冷却不应阻塞 B");
    };
    let mut health = Box::pin(gate.health_notified(&slow.rate_scope));
    b2.report_success();
    assert!(futures_util::poll!(&mut health).is_pending());
    drop((b, b2));
    assert!(futures_util::poll!(&mut queued_a).is_pending());
    gate.clear_recovery_block(&fast.rate_scope);
    assert!(gate.cooldown_remaining(&slow.rate_scope).is_some());
    tokio::time::advance(Duration::from_secs(5)).await;
    let mut probe = queued_a.await.unwrap();
    probe.report_success();
    assert!(futures_util::poll!(&mut health).is_ready());
}

#[test]
fn invalid_model_runtime_is_rejected_before_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    fs::create_dir(&home).unwrap();
    let boot = core_config(&home, dir.path(), vec![]);
    for bad in [
        "timeout_secs = -1",
        "retry.max_attempts = 0",
        "retry.max_backoff_secs = inf",
        "retry.initial_backoff_secs = -1",
        "retry.unknown = true",
    ] {
        fs::write(
            home.join("config.toml"),
            format!("{}{bad}\n", provider_config("test")),
        )
        .unwrap();
        assert!(ResolvedConfig::load(&boot).is_err(), "{bad}");
    }
}

#[test]
fn openai_verbosity_follows_protocol_switch_before_model_overrides() {
    use moc_protocol::ConfigScope;
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let boot = core_config(dir.path(), dir.path(), vec![]);
    let scope = ConfigScope::Global;
    fs::write(
        boot.home.join("config.toml"),
        r#"
[providers.p]
api = "openai_chat"
base_url = "https://example.invalid"
extra_body.verbosity = "low"
[providers.p.models.m]
compat.extra_body.verbosity = "high"
"#,
    )
    .unwrap();
    let mut view = editor::inspect(&boot, scope, &boot.cwd).unwrap();
    let provider = &mut view.document["providers"]["p"];
    provider["api"] = json!("openai_responses");
    provider["extra_body"]["text"] = json!({"verbosity":"medium","format":{"type":"text"}});
    let saved = editor::save_with_view(
        &boot,
        scope,
        &boot.cwd,
        view.document,
        &view.revision,
        |_, _, _| Ok(()),
    )
    .unwrap();
    let provider = &saved.saved_document["providers"]["p"];
    assert_eq!(
        provider["extra_body"],
        json!({"text":{"verbosity":"medium","format":{"type":"text"}}})
    );
    assert_eq!(
        provider["models"]["m"]["compat"]["extra_body"],
        json!({"text":{"verbosity":"high"}})
    );

    let model = saved.resolved.resolve_model("p/m").unwrap();
    let request = moc_llm::ChatRequest {
        messages: vec![moc_llm::Message::user_text("问题")],
        ..Default::default()
    };
    let body = moc_llm::inspect_request(&model.llm, &request, true)
        .unwrap()
        .body;
    assert!(body.get("verbosity").is_none());
    assert_eq!(
        body["text"],
        json!({"verbosity":"high","format":{"type":"text"}})
    );

    let mut view = saved.view;
    view.document["providers"]["p"]["api"] = json!("openai_chat");
    let chat = editor::save(&boot, scope, &boot.cwd, view.document, &view.revision).unwrap();
    let model = chat.resolve_model("p/m").unwrap();
    assert_eq!(model.llm.extra_body["verbosity"], "high");
    assert!(!model.llm.extra_body.contains_key("text"));
    assert_eq!(
        model.llm.extra_body["response_format"],
        json!({"type":"text"})
    );
}

#[test]
fn wildcard_model_defaults_merge_before_provider_overrides() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    fs::write(
        home.join("config.toml"),
        r#"
[models.roles]
default = "p/ag/gpt-5.6-sol:high"
explore = "p/ag/gpt-5.6-sol:high"
plan = "p/ag/gpt-5.6-sol:max"

[defaults.models."*gpt-5.6-sol"]
context_window = 500000
max_output_tokens = 384000
reasoning = true
thinking_levels = ["high", "max"]
input = ["text", "image"]

[defaults.models."*gpt-5.6-sol".compat]
developer_role = true
extra_body.verbosity = "low"
extra_body.reasoning.effort = "low"

[providers.p]
api = "openai_responses"
base_url = "https://example.invalid"

[providers.p.models."ag/gpt-5.6-sol"]
max_output_tokens = 128000
compat.extra_body.reasoning_effort = "high"
"#,
    )
    .expect("写配置");

    let config = ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new()))
        .expect("通配模型默认值可解析");
    let model = config.require_last_model().expect("解析模型");
    assert_eq!(model.context_window, 500_000);
    assert_eq!(model.max_output_tokens, 128_000);
    assert!(model.capabilities.reasoning);
    assert!(model.capabilities.image);
    assert_eq!(
        model.thinking_levels,
        vec![ThinkingLevel::High, ThinkingLevel::Max]
    );
    assert!(model.llm.wire.developer_role);
    assert_eq!(model.llm.extra_body["text"]["verbosity"], "low");
    assert_eq!(model.llm.extra_body["reasoning"]["effort"], "high");
    assert!(!model.llm.extra_body.contains_key("reasoning_effort"));
    assert!(!model.llm.extra_body.contains_key("verbosity"));
}

#[test]
fn reasoning_defaults_to_standard_effort_levels() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    fs::write(
            home.join("config.toml"),
            "[models.roles]\ndefault='p/m:max'\nexplore='p/m:low'\nplan='p/m:max'\n[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.m]\nreasoning=true\n",
        )
        .expect("写配置");
    let config = ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new()))
        .expect("默认思考等级可解析");
    assert_eq!(
        config
            .require_last_model()
            .expect("解析模型")
            .thinking_levels,
        vec![
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::Xhigh,
            ThinkingLevel::Max,
            ThinkingLevel::Off,
        ]
    );
    assert_eq!(config.resolve_model("p/m").unwrap().selector, "p/m:low");
    assert!(config.resolve_model("p/m:off").is_ok());
}

#[test]
fn thinking_levels_control_off_for_selectors_and_api_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let boot = core_config(dir.path(), dir.path(), Vec::new());
    let load = |settings: &str| {
        fs::write(
            dir.path().join("config.toml"),
            format!("[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.m]\n{settings}\n"),
        )
        .unwrap();
        ResolvedConfig::load(&boot)
    };
    let cfg = load("thinking_levels=['off','high']").unwrap();
    assert_eq!(cfg.resolve_model("p/m").unwrap().selector, "p/m:off");
    assert!(cfg.resolve_model("p/m:high").is_ok());
    let cfg = load("thinking_levels=['off']").unwrap();
    assert_eq!(cfg.resolve_model("p/m").unwrap().selector, "p/m:off");
    assert!(cfg.resolve_model("p/m:high").is_err());
    let cfg = load("thinking_levels=['high']").unwrap();
    assert!(cfg.resolve_model("p/m:off").is_err());
    assert!(cfg.resolve_model("fusion:p/m+p/m:off").is_err());
    assert!(load("thinking_levels=[]").is_err());
    assert!(load("thinking_levels=['high']\ncompat.extra_body.reasoning_effort='none'").is_err());
    let cfg =
        load("thinking_levels=['high','off']\ncompat.extra_body.reasoning_effort='none'").unwrap();
    assert_eq!(cfg.resolve_model("p/m").unwrap().selector, "p/m:off");
}

#[test]
fn validates_standard_tool_concurrency_limit() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    fs::write(
        home.join("config.toml"),
        format!(
            "{}\n[tools]\nmax_concurrent_calls = 0\n",
            provider_config("literal")
        ),
    )
    .expect("写配置");
    assert!(ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).is_err());
}

#[test]
fn legacy_roles_migrate_without_restoring_plan_model_behavior() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let provider = "[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.m]\n[providers.p.models.other]\n";
    fs::write(
        home.join("config.toml"),
        format!("[models.roles]\ndefault='p/m'\nplan='p/missing'\n{provider}"),
    )
    .unwrap();
    let boot = core_config(&home, dir.path(), Vec::new());
    let config = ResolvedConfig::load(&boot).unwrap();
    // 未显式写 reasoning 时默认开启思考，因此 `p/m` 规范化为默认思考等级 `low`。
    assert_eq!(config.require_last_model().unwrap().selector, "p/m:low");
    assert!(config.resolve_model("default").is_err());
    assert!(config.resolve_model("plan").is_err());
    selection::save(&home, "p/other:off", 0, str::to_owned).unwrap();
    let reloaded = ResolvedConfig::load(&boot).unwrap();
    assert_eq!(
        reloaded.require_last_model().unwrap().selector,
        "p/other:off"
    );
    let view = editor::inspect(&boot, moc_protocol::ConfigScope::Global, dir.path()).unwrap();
    assert!(view.document.pointer("/models/roles/default").is_none());
    assert!(view.effective.pointer("/models/roles/plan").is_none());
    fs::write(home.join("config.toml"), "[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.m]\n").unwrap();
    let removed = ResolvedConfig::load(&boot).unwrap();
    assert!(removed.last_model().unwrap().is_none());
    assert!(removed.require_last_model().is_err());
    fs::write(
        home.join("config.toml"),
        format!("[models.roles]\nexplore='none'\n{provider}"),
    )
    .unwrap();
    assert_eq!(ResolvedConfig::load(&boot).unwrap().roles.explore, "none");
}

#[test]
fn editor_inspect_preserves_wildcard_model_defaults_for_editing() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        "[defaults.models.\"gpt-5*\"]\ncontext_window=400000\nreasoning=true\n[providers.openai]\napi='openai_responses'\nbase_url='https://api.openai.com/v1'\n[providers.openai.models.\"gpt-5.4\"]\n",
    )
    .unwrap();
    let boot = core_config(&home, dir.path(), Vec::new());
    let view = editor::inspect(&boot, moc_protocol::ConfigScope::Global, dir.path()).unwrap();
    // 既要应用到匹配的模型上，也要在编辑器视图里保留规则本身及其可编辑字段。
    assert_eq!(
        view.effective["providers"]["openai"]["models"]["gpt-5.4"]["context_window"],
        400000
    );
    assert_eq!(
        view.effective["defaults"]["models"]["gpt-5*"]["context_window"],
        400000
    );
    assert!(
        view.fields
            .iter()
            .any(|field| { field.path == ["defaults", "models", "gpt-5*", "context_window"] })
    );
}

#[test]
fn recent_models_deduplicate_by_model_and_skip_unavailable() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let provider = "[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n[providers.p.models.a]\nthinking_levels=['low','high']\n[providers.p.models.b]\nreasoning=false\n[providers.p.models.c]\nreasoning=false\n";
    fs::write(
        home.join("config.toml"),
        format!("[models]\nrecent=3\n{provider}"),
    )
    .unwrap();
    let boot = core_config(&home, dir.path(), Vec::new());
    let config = ResolvedConfig::load(&boot).unwrap();
    for selector in ["p/a:high", "p/b", "fusion:p/a:low+p/b", "p/c", "p/a:low"] {
        config
            .remember_model(&config.resolve_model(selector).unwrap())
            .unwrap();
    }
    let selectors = |config: &ResolvedConfig| {
        config
            .recent_models()
            .unwrap()
            .into_iter()
            .map(|model| model.selector)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        selectors(&config),
        ["p/a:low", "p/c:off", "fusion:p/a:low+p/b:off"]
    );
    assert_eq!(config.require_last_model().unwrap().selector, "p/a:low");
    // 不可用模型跳过后由更早的历史补足名额；固定后的补位遵循同一规则。
    fs::write(
        home.join("config.toml"),
        format!(
            "[models]\nrecent=3\n{}",
            provider.replace("[providers.p.models.c]\nreasoning=false\n", "")
        ),
    )
    .unwrap();
    assert_eq!(
        selectors(&ResolvedConfig::load(&boot).unwrap()),
        ["p/a:low", "fusion:p/a:low+p/b:off", "p/b:off"]
    );
}

#[test]
fn pinned_models_keep_order_and_do_not_consume_recent_slots_or_select_models() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        "[models]\nrecent=2\n[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n\
[providers.p.models.a]\nthinking_levels=['low','high']\n\
[providers.p.models.b]\nreasoning=false\n[providers.p.models.c]\nreasoning=false\n\
[providers.p.models.\"qwen:8b\"]\nreasoning=false\n",
    )
    .unwrap();
    let boot = core_config(&home, dir.path(), Vec::new());
    let mut config = ResolvedConfig::load(&boot).unwrap();
    config.set_model_pinned("p/a", true).unwrap();
    config.set_model_pinned("p/qwen:8b", true).unwrap();
    config.set_model_pinned("p/a", true).unwrap();
    assert_eq!(config.pinned_models().unwrap(), ["p/qwen:8b", "p/a"]);
    assert!(config.last_model().unwrap().is_none());
    assert!(config.recent_models().unwrap().is_empty());
    for invalid in ["p/missing", "p/a:high", "fusion:p/a+p/b"] {
        assert!(config.set_model_pinned(invalid, true).is_err());
    }
    config.set_model_pinned("p/a", false).unwrap();
    for selector in ["p/c", "p/b", "p/a:high"] {
        config
            .remember_model(&config.resolve_model(selector).unwrap())
            .unwrap();
    }
    config.set_model_pinned("p/a", true).unwrap();
    assert_eq!(
        config.unpinned_recent_models().unwrap().len(),
        2,
        "固定后从历史补足名额"
    );
    // 恢复原固定顺序，后续使用不应重排。
    config.set_model_pinned("p/qwen:8b", false).unwrap();
    config.set_model_pinned("p/qwen:8b", true).unwrap();
    for selector in ["p/a:high", "p/b", "p/c", "p/a:low"] {
        config
            .remember_model(&config.resolve_model(selector).unwrap())
            .unwrap();
    }
    let recent = |config: &ResolvedConfig| {
        config
            .unpinned_recent_models()
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(recent(&config), ["p/c", "p/b"]);
    assert_eq!(config.pinned_models().unwrap(), ["p/qwen:8b", "p/a"]);
    assert_eq!(config.model_levels().unwrap()["p/a"], "low");

    // 取消固定按真实使用顺序回到 Recent，不把刚取消的旧模型推到第一位。
    config
        .remember_model(&config.resolve_model("p/b").unwrap())
        .unwrap();
    config.set_model_pinned("p/a", false).unwrap();
    assert_eq!(recent(&config), ["p/b", "p/a"]);
    assert_eq!(config.require_last_model().unwrap().id, "p/b");
    // 从未使用的固定项取消后不出现在 Recent。
    config.set_model_pinned("p/qwen:8b", false).unwrap();
    assert_eq!(recent(&config), ["p/b", "p/a"]);
    config.set_model_pinned("p/a", true).unwrap();
    assert_eq!(recent(&config), ["p/b", "p/c"]);

    config.recent_limit = 0;
    config
        .remember_model(&config.resolve_model("p/a:high").unwrap())
        .unwrap();
    assert!(recent(&config).is_empty());
    assert_eq!(config.pinned_models().unwrap(), ["p/a"]);
    assert_eq!(
        ResolvedConfig::load(&boot)
            .unwrap()
            .pinned_models()
            .unwrap(),
        ["p/a"]
    );
}

#[test]
fn model_levels_survive_recent_eviction_prune_deleted_and_preserve_disabled() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let cfg_text = |extra_a: &str, include_c: bool| {
        let model_c = if include_c {
            "[providers.p.models.c]\nreasoning=true\nthinking_levels=['low','high','xhigh']\n"
        } else {
            ""
        };
        format!(
            "[models]\nrecent=1\n\
[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n\
[providers.p.models.a]\nreasoning=true\nthinking_levels=['low','high','xhigh']\n{extra_a}\
[providers.p.models.b]\nreasoning=true\nthinking_levels=['low','high','xhigh']\n\
{model_c}\
[providers.p.models.\"qwen3:8b\"]\nreasoning=true\nthinking_levels=['low','high','off']\n"
        )
    };
    fs::write(home.join("config.toml"), cfg_text("", true)).unwrap();
    let boot = core_config(&home, dir.path(), Vec::new());
    let config = ResolvedConfig::load(&boot).unwrap();

    // 超过 recent=1 上限后，更早模型的思考等级仍应保留在 model_levels 中。
    for selector in ["p/a:high", "p/c:low", "p/b:xhigh"] {
        config
            .remember_model(&config.resolve_model(selector).unwrap())
            .unwrap();
    }
    let levels = config.model_levels().unwrap();
    assert_eq!(levels.get("p/a").map(String::as_str), Some("high"));
    assert_eq!(levels.get("p/b").map(String::as_str), Some("xhigh"));
    assert_eq!(levels.get("p/c").map(String::as_str), Some("low"));
    config.set_model_pinned("p/a", true).unwrap();
    config.set_model_pinned("p/c", true).unwrap();

    // 仅清理差集时，其他项目专属模型的持久化记忆不应被误删。
    let other_project_cfg_text = format!(
        "{}\n[providers.other]\napi='openai_chat'\nbase_url='https://example.invalid'\n\
[providers.other.models.custom]\nreasoning=true\nthinking_levels=['low','high']\n",
        cfg_text("", true)
    );
    let project_b = dir.path().join("project_b");
    fs::create_dir_all(project_b.join(".moc")).unwrap();
    fs::write(project_b.join(".moc/config.toml"), other_project_cfg_text).unwrap();
    let cfg_b = config.for_project(&project_b).unwrap();
    cfg_b
        .remember_model(&cfg_b.resolve_model("other/custom:high").unwrap())
        .unwrap();
    cfg_b.set_model_pinned("other/custom", true).unwrap();
    // 在无 project_b 配置的上下文中切模型或按差集清理，other/custom 必须保留。
    config
        .remember_model(&config.resolve_model("p/b:xhigh").unwrap())
        .unwrap();

    // 暂存停用（enabled=false）时对前端隐藏，但 prune 不清除其持久化记忆。
    fs::write(home.join("config.toml"), cfg_text("enabled=false\n", true)).unwrap();
    let disabled_cfg = ResolvedConfig::load(&boot).unwrap();
    disabled_cfg.prune_removed_models(&config).unwrap();
    assert!(!disabled_cfg.model_levels().unwrap().contains_key("p/a"));
    assert_eq!(disabled_cfg.pinned_models().unwrap(), ["p/c"]);
    // 删除 p/c 后执行差集 prune，p/c 必须自动移除，而停用的 p/a 与跨项目的 other/custom 仍保留。
    fs::write(home.join("config.toml"), cfg_text("enabled=false\n", false)).unwrap();
    let deleted_cfg = ResolvedConfig::load(&boot).unwrap();
    deleted_cfg.prune_removed_models(&disabled_cfg).unwrap();
    let raw = fs::read_to_string(home.join("model-selection.toml")).unwrap();
    assert!(!raw.contains("p/c"), "已删除的模型应从记忆文件清理：{raw}");
    assert!(raw.contains("p/a"), "仅停用的模型应保留等级记忆：{raw}");
    assert!(
        raw.contains("other/custom"),
        "其他项目专属模型的记忆不应被误删：{raw}"
    );

    // 重新启用 p/a 后应立刻恢复之前记住的 high。
    fs::write(home.join("config.toml"), cfg_text("", false)).unwrap();
    let restored = ResolvedConfig::load(&boot).unwrap();
    assert_eq!(restored.pinned_models().unwrap(), ["p/a"]);
    assert_eq!(
        restored
            .model_levels()
            .unwrap()
            .get("p/a")
            .map(String::as_str),
        Some("high")
    );

    // 含冒号的裸模型 ID 在标题角色下不带等级时应解析为 off，显式 :low 时保留 low。
    fs::write(
        home.join("config.toml"),
        format!(
            "[models.roles]\ntitle='p/qwen3:8b'\n{}",
            cfg_text("", false)
        ),
    )
    .unwrap();
    let bare_title = ResolvedConfig::load(&boot)
        .unwrap()
        .resolve_title_model("p/b:xhigh")
        .unwrap()
        .unwrap();
    assert_eq!(bare_title.id, "p/qwen3:8b");
    assert_eq!(bare_title.thinking_level, ThinkingLevel::Off);

    fs::write(
        home.join("config.toml"),
        format!(
            "[models.roles]\ntitle='p/qwen3:8b:low'\n{}",
            cfg_text("", false)
        ),
    )
    .unwrap();
    let low_title = ResolvedConfig::load(&boot)
        .unwrap()
        .resolve_title_model("p/b:xhigh")
        .unwrap()
        .unwrap();
    assert_eq!(low_title.id, "p/qwen3:8b");
    assert_eq!(low_title.thinking_level, ThinkingLevel::Low);
}

#[test]
fn web_fetch_follows_its_own_switch() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    fs::write(home.join("config.toml"), provider_config("literal")).expect("写配置");
    let config =
        ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).expect("配置可解析");
    let registry = crate::tools::ToolRegistry::new();
    let visible = |config: &ResolvedConfig, name: &str| {
        registry.get(name).is_some_and(|tool| {
            crate::service::mode::tool_enabled(name, tool.origin(), false, config)
        })
    };
    assert!(visible(&config, "web_fetch"), "抓取不依赖密钥");

    fs::write(
        home.join("config.toml"),
        format!(
            "{}\n[web_fetch]\nenabled=false\n",
            provider_config("literal")
        ),
    )
    .expect("写配置");
    let config =
        ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).expect("配置可解析");
    assert!(!visible(&config, "web_fetch"), "独立开关隐藏抓取");
}

#[test]
fn todo_reminder_intervals_replace_the_per_prompt_limit() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    let path = home.join("config.toml");
    let load = |settings: &str| {
        fs::write(&path, format!("[tools.todo]\n{settings}")).expect("写配置");
        ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new()))
    };
    let todo = load("reminders_max=3").expect("兼容旧配置").tools.todo;
    assert_eq!(todo.reminders_after, 20);
    assert_eq!(todo.reminders_max_interval, 80);
    for settings in ["reminders_after=0", "reminders_max_interval=19"] {
        let error = load(settings).err().expect("应拒绝无效提醒间隔");
        assert!(error.to_string().contains("reminders_after"), "{error}");
    }
}

#[test]
fn limits_reject_removed_knobs_and_invalid_deadlines() {
    // 已移除的轮数／字节／token／调用数上限必须被拒绝，避免旧配置静默失效。
    for (snippet, expected) in [
        ("max_turns_per_prompt=1\n", "max_turns_per_prompt"),
        ("max_response_bytes=1\n", "max_response_bytes"),
        (
            "max_response_duration_secs=1\n",
            "max_response_duration_secs",
        ),
        ("max_prompt_bytes=1\n", "max_prompt_bytes"),
        ("max_prompt_output_tokens=1\n", "max_prompt_output_tokens"),
        ("max_tool_calls_per_prompt=1\n", "max_tool_calls_per_prompt"),
        ("max_prompt_duration_secs=1\n", "max_prompt_duration_secs"),
        ("connect_deadline_secs=0\n", "必须大于 0"),
        ("request_warn_secs=0\n", "必须大于 0"),
        ("connect_deadline_secs=604801\n", "不得超过 7 天"),
    ] {
        let dir = tempfile::tempdir().expect("临时目录");
        let home = dir.path().join("home");
        fs::create_dir_all(&home).expect("创建 home");
        fs::write(
            home.join("config.toml"),
            format!("{}\n[limits]\n{snippet}", provider_config("literal")),
        )
        .expect("写配置");
        let error = match ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())) {
            Ok(_) => panic!("{snippet} 应被拒绝"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(expected),
            "unexpected error for {snippet}: {error}"
        );
    }
}

#[test]
fn limits_defaults_cover_loop_detection_and_deadlines() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    fs::write(home.join("config.toml"), provider_config("literal")).expect("写配置");
    let config =
        ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())).expect("配置可解析");
    assert_eq!(config.limits.connect_deadline_secs, 900);
    assert_eq!(config.limits.request_warn_secs, 900);
    assert!(config.limits.loop_detection);
    assert_eq!(config.limits.max_length_continues, 2);
}

#[test]
fn rejects_invalid_web_fetch_settings() {
    for (snippet, expected) in [
        ("timeout_secs=0\n", "web_fetch.timeout_secs"),
        ("max_bytes=0\n", "web_fetch.max_bytes"),
        ("max_chars=0\n", "web_fetch.max_chars"),
    ] {
        let dir = tempfile::tempdir().expect("临时目录");
        let home = dir.path().join("home");
        fs::create_dir_all(&home).expect("创建 home");
        fs::write(
            home.join("config.toml"),
            format!("{}\n[web_fetch]\n{snippet}", provider_config("literal")),
        )
        .expect("写配置");
        let error = match ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())) {
            Ok(_) => panic!("{snippet} 应被拒绝"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(expected),
            "unexpected error for {snippet}: {error}"
        );
    }
}

#[test]
fn feature_flags_follow_overrides_and_existing_sections() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    let cwd = dir.path().join("work");
    fs::create_dir_all(&home).expect("创建 home");
    fs::create_dir_all(&cwd).expect("创建 cwd");
    let config_path = home.join("config.toml");
    fs::write(&config_path, provider_config("literal")).expect("写配置");
    let config = ResolvedConfig::load(&core_config(&home, &cwd, vec![])).expect("默认配置可解析");
    // 默认全开：自有键走注册表默认，已有段读各自 enabled。
    assert!(config.feature_enabled(FeatureFlag::Ptc));
    assert!(config.feature_enabled(FeatureFlag::Browser));
    assert!(!config.feature_enabled(FeatureFlag::Report));
    assert!(
        config
            .features
            .engine_available(moc_protocol::SessionEngine::Ptc)
    );

    fs::write(
        &config_path,
        format!(
            "{}\n[features]\nptc=false\n[workflow]\nenabled=false\n[tools.browser]\nenabled=false\n[tools.report]\nenabled=true\n",
            provider_config("literal")
        ),
    )
    .expect("写覆盖配置和旧版配置段");
    let config = ResolvedConfig::load(&core_config(&home, &cwd, vec![])).expect("覆盖配置可解析");
    assert!(!config.feature_enabled(FeatureFlag::Ptc));
    assert!(
        !config
            .features
            .engine_available(moc_protocol::SessionEngine::Ptc)
    );
    assert!(
        config
            .features
            .engine_available(moc_protocol::SessionEngine::Standard)
    );
    assert!(!config.feature_enabled(FeatureFlag::Browser));
    assert!(config.feature_enabled(FeatureFlag::Report));
    assert!(
        config.feature_enabled(FeatureFlag::Clm),
        "未覆盖的键保持默认"
    );
}

#[test]
fn feature_flags_reject_unknown_and_foreign_keys() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("创建 home");
    fs::write(
        home.join("config.toml"),
        format!("{}\n[features]\nbogus=true\n", provider_config("literal")),
    )
    .expect("写配置");
    let error = match ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())) {
        Ok(_) => panic!("未知 features 键应报错"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("features.bogus"));

    // 挂在已有配置段上的键在 [features] 里拒绝并指向正确路径。

    fs::write(
        home.join("config.toml"),
        format!(
            "{}\n[features]\nbrowser=false\n",
            provider_config("literal")
        ),
    )
    .expect("写配置");
    let error = match ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())) {
        Ok(_) => panic!("browser 应由 tools.browser.enabled 控制"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("tools.browser.enabled"));

    fs::write(
        home.join("config.toml"),
        format!("{}\n[features]\nreport=true\n", provider_config("literal")),
    )
    .expect("写配置");
    let error = match ResolvedConfig::load(&core_config(&home, dir.path(), Vec::new())) {
        Ok(_) => panic!("report 应由 tools.report.enabled 控制"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("tools.report.enabled"));
}

#[test]
fn model_role_references_follow_project_overrides_and_reject_cycles() {
    let dir = tempfile::tempdir().unwrap();
    let boot = core_config(dir.path(), dir.path(), Vec::new());
    let load = |roles: &str| {
        let settings = toml::from_str(&format!(
            "[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n\
             [providers.p.models.m]\n[models.roles]\n{roles}"
        ))
        .unwrap();
        ResolvedConfig::load_with_settings(&boot, Some(settings))
    };
    let cfg = load(
        "explore='role:browser'\nbrowser='role:boost_worker'\nboost_worker='p/m:low'\n\
         title='role:explore'\nplan_reviewer='role:explore'\nboost_improver='role:plan_reviewer'\n\
         approval='role:boost_worker'",
    )
    .unwrap();
    assert_eq!(cfg.roles.boost_improver, "p/m:low");
    assert_eq!(
        cfg.resolve_title_model("p/m:high")
            .unwrap()
            .unwrap()
            .selector,
        "p/m:low"
    );
    fs::create_dir(dir.path().join(".moc")).unwrap();
    let project = dir.path().join(".moc/config.toml");
    fs::write(&project, "[models.roles]\nboost_worker='inherit'").unwrap();
    let local = cfg.for_project(dir.path()).unwrap();
    assert_eq!(local.roles.explore, "inherit");
    assert_eq!(local.roles.plan_reviewer, "inherit");
    assert_eq!(local.roles.approval, "p/m:low");
    fs::write(&project, "[models.roles]\nboost_worker='role:explore'").unwrap();
    let error = cfg
        .for_project(dir.path())
        .err()
        .unwrap()
        .detail()
        .to_owned();
    assert!(
        error.contains("explore -> browser -> boost_worker -> explore"),
        "{error}"
    );

    for roles in [
        "title='role:title'",
        "explore='role:browser'\nbrowser='role:explore'",
        "explore='role:image_gen'",
        "image_gen='role:explore'",
        "browser='role:missing'",
        "browser='role:title'\ntitle='local'",
        "title='role:explore'\nexplore='none'",
        "approval='role:browser'",
    ] {
        assert!(load(roles).is_err(), "{roles}");
    }
}

#[test]
fn title_role_and_language_resolution() {
    let dir = tempfile::tempdir().expect("临时目录");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let provider = "[providers.p]\napi='openai_chat'\nbase_url='https://example.invalid'\n\
        [providers.p.models.main]\nreasoning=true\nthinking_levels=['low','high']\n\
        [providers.p.models.fast]\nreasoning=true\nthinking_levels=['low','high','off']\n";

    // 主模型不支持 off，标题使用模型默认等级，不继承会话的 high。
    fs::write(home.join("config.toml"), provider).unwrap();
    let boot = core_config(&home, dir.path(), Vec::new());
    let cfg = ResolvedConfig::load(&boot).unwrap();
    assert_eq!(cfg.roles.title, "inherit");
    assert!(!cfg.roles.title_fallback_to_main);
    assert_eq!(cfg.session.title_language, "auto");
    let inherited = cfg.resolve_title_model("p/main:high").unwrap().unwrap();
    assert_eq!(inherited.id, "p/main");
    assert_eq!(inherited.thinking_level, ThinkingLevel::Low);
    let from_fusion = cfg
        .resolve_title_model("fusion:p/main:high+p/fast:low")
        .unwrap()
        .unwrap();
    assert_eq!(from_fusion.id, "p/main");
    assert_eq!(from_fusion.thinking_level, ThinkingLevel::Low);

    // 支持 off 的标题模型优先关闭思考，显式指定的等级优先。
    fs::write(
        home.join("config.toml"),
        format!("[models.roles]\ntitle='p/fast'\n[session]\ntitle_language='粤语'\n{provider}"),
    )
    .unwrap();
    let cfg = ResolvedConfig::load(&boot).unwrap();
    assert_eq!(cfg.session.title_language, "粤语");
    let explicit_bare = cfg.resolve_title_model("p/main:high").unwrap().unwrap();
    assert_eq!(explicit_bare.id, "p/fast");
    assert_eq!(explicit_bare.thinking_level, ThinkingLevel::Off);
    assert!(
        cfg.resolve_title_fallback("p/main:high", &explicit_bare)
            .unwrap()
            .is_none()
    );

    fs::write(
        home.join("config.toml"),
        format!("[models.roles]\ntitle='p/fast:low'\ntitle_fallback_to_main=true\n{provider}"),
    )
    .unwrap();
    let cfg = ResolvedConfig::load(&boot).unwrap();
    let explicit_level = cfg.resolve_title_model("p/main:high").unwrap().unwrap();
    assert_eq!(explicit_level.id, "p/fast");
    assert_eq!(explicit_level.thinking_level, ThinkingLevel::Low);
    let fallback = cfg
        .resolve_title_fallback("fusion:p/main:high+p/fast:low", &explicit_level)
        .unwrap()
        .unwrap();
    assert_eq!(fallback.id, "p/main");
    assert_eq!(fallback.thinking_level, ThinkingLevel::Low);
    assert!(
        cfg.resolve_title_fallback("p/fast:high", &explicit_level)
            .unwrap()
            .is_none()
    );

    // local 模式返回 None；非法控制字符语言被拒绝。
    fs::write(
        home.join("config.toml"),
        format!("[models.roles]\ntitle='local'\n{provider}"),
    )
    .unwrap();
    let cfg = ResolvedConfig::load(&boot).unwrap();
    assert!(cfg.resolve_title_model("p/main:high").unwrap().is_none());

    fs::write(
        home.join("config.toml"),
        format!("[session]\ntitle_language=\"zh\\nignore\"\n{provider}"),
    )
    .unwrap();
    assert!(ResolvedConfig::load(&boot).is_err());
}
