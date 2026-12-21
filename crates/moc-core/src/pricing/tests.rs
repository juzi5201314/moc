use super::*;
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn parse_models_dev_litellm_openrouter_and_custom() {
    // 1. models.dev（USD / 1M）
    let md = json!({
        "anthropic": {
            "models": {
                "claude-sonnet-4-5": {
                    "id": "claude-sonnet-4-5",
                    "canonical_model_id": "anthropic/claude-sonnet-4-5",
                    "cost": {
                        "input": 3.0,
                        "output": 15.0,
                        "cache_read": 0.3,
                        "cache_write": 3.75
                    }
                },
                "claude-legacy": {
                    "id": "claude-legacy",
                    "status": "deprecated",
                    "cost": { "input": 8.0, "output": 24.0 }
                }
            }
        },
        "github-copilot": {
            "models": {
                "claude-sonnet-4-5": {
                    "id": "claude-sonnet-4-5",
                    "cost": { "input": 0.0, "output": 0.0 }
                }
            }
        }
    });
    let md_entries = parse::parse_models_dev(&md);
    assert_eq!(md_entries.len(), 3);
    let sonnet = md_entries
        .iter()
        .find(|e| e.provider == "anthropic" && e.model_id == "claude-sonnet-4-5")
        .expect("anthropic sonnet");
    assert_eq!(sonnet.pricing.input, 3.0);
    assert_eq!(sonnet.pricing.output, 15.0);
    assert_eq!(sonnet.pricing.cache_read, Some(0.3));
    assert_eq!(sonnet.pricing.cache_write, Some(3.75));
    assert!(!sonnet.deprecated);

    // 2. LiteLLM（USD / token → ×1e6，跳过 sample_spec 与 embedding）
    let ll = json!({
        "sample_spec": { "input_cost_per_token": 0.0, "output_cost_per_token": 0.0 },
        "text-embedding-3-large": {
            "mode": "embedding",
            "input_cost_per_token": 1.3e-7,
            "output_cost_per_token": 0.0
        },
        "gpt-4o-2024-11-20": {
            "litellm_provider": "openai",
            "mode": "chat",
            "input_cost_per_token": 2.5e-6,
            "output_cost_per_token": 1e-5,
            "cache_read_input_token_cost": 1.25e-6
        },
        "deepseek/deepseek-reasoner": {
            "litellm_provider": "deepseek",
            "mode": "chat",
            "input_cost_per_token": 5.5e-7,
            "output_cost_per_token": 2.19e-6,
            "cache_read_input_token_cost": 1.4e-7
        }
    });
    let ll_entries = parse::parse_litellm(&ll);
    assert_eq!(ll_entries.len(), 2);
    let ds = ll_entries
        .iter()
        .find(|e| e.model_id == "deepseek-reasoner")
        .expect("deepseek-reasoner");
    assert_eq!(ds.provider, "deepseek");
    assert_eq!(ds.pricing.input, 0.55);
    assert_eq!(ds.pricing.output, 2.19);
    assert_eq!(ds.pricing.cache_read, Some(0.14));

    // 3. OpenRouter（字符串 USD / token，过滤负数动态路由）
    let or = json!({
        "data": [
            {
                "id": "openrouter/auto",
                "pricing": { "prompt": "-1", "completion": "-1" }
            },
            {
                "id": "anthropic/claude-sonnet-4.5",
                "canonical_slug": "anthropic/claude-sonnet-4.5-20250929",
                "pricing": {
                    "prompt": "0.000003",
                    "completion": "0.000015",
                    "input_cache_read": "0.0000003",
                    "input_cache_write": "0.00000375"
                }
            },
            {
                "id": "deepseek/deepseek-r1:free",
                "pricing": { "prompt": "0", "completion": "0" }
            }
        ]
    });
    let or_entries = parse::parse_openrouter(&or);
    assert_eq!(or_entries.len(), 2);
    assert_eq!(or_entries[0].pricing.input, 3.0);
    assert_eq!(or_entries[0].pricing.output, 15.0);
    assert_eq!(or_entries[0].pricing.cache_read, Some(0.3));
    assert_eq!(or_entries[0].pricing.cache_write, Some(3.75));
    assert_eq!(
        or_entries[0].canonical_id.as_deref(),
        Some("anthropic/claude-sonnet-4.5-20250929")
    );

    // 4. 自定义简化映射表（自动嗅探）
    let custom = json!({
        "my-model": { "input": 1.2, "output": 4.8, "cache_read": 0.12 }
    });
    let custom_entries = parse::parse_auto(&custom);
    assert_eq!(custom_entries.len(), 1);
    assert_eq!(custom_entries[0].pricing.input, 1.2);
    assert_eq!(custom_entries[0].pricing.output, 4.8);
}

#[test]
fn matcher_handles_aliases_relays_dates_dots_free_and_local() {
    let md_idx = SourceIndex::build(
        "models.dev".into(),
        parse::parse_models_dev(&json!({
            "anthropic": {
                "models": {
                    "claude-sonnet-4-5": {
                        "canonical_model_id": "anthropic/claude-sonnet-4-5",
                        "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75 }
                    }
                }
            },
            "github-copilot": {
                "models": {
                    "claude-sonnet-4-5": {
                        "cost": { "input": 0.0, "output": 0.0 }
                    }
                }
            },
            "google": {
                "models": {
                    "gemini-2.5-pro": {
                        "cost": { "input": 1.25, "output": 10.0, "cache_read": 0.3125 }
                    }
                }
            },
            "openai": {
                "models": {
                    "gpt-5": { "cost": { "input": 1.25, "output": 10.0, "cache_read": 0.125 } },
                    "gpt-5-mini": { "cost": { "input": 0.25, "output": 2.0, "cache_read": 0.025 } }
                }
            }
        })),
    );
    let or_idx = SourceIndex::build(
        "openrouter".into(),
        parse::parse_openrouter(&json!({
            "data": [
                {
                    "id": "anthropic/claude-sonnet-4.5",
                    "pricing": { "prompt": "0.0000033", "completion": "0.0000165" }
                },
                {
                    "id": "deepseek/deepseek-r1:free",
                    "pricing": { "prompt": "0", "completion": "0" }
                },
                {
                    "id": "deepseek/deepseek-r1",
                    "pricing": { "prompt": "0.00000055", "completion": "0.00000219" }
                }
            ]
        })),
    );
    let sources = [&md_idx, &or_idx];

    // 1. 中转网关 + 点号/连字符 + 日期快照：必须匹配原厂 anthropic（绝不能匹配 github-copilot 的 $0）
    let m = resolve_across_sources(
        &sources,
        "my-relay",
        "claude-sonnet-4.5-20250929",
        Some("https://relay.example.com/v1"),
    )
    .expect("matched relay claude");
    assert_eq!(m.source, "models.dev");
    assert_eq!(m.pricing.input, 3.0);
    assert_eq!(m.pricing.output, 15.0);

    // 2. Gemini 别名与 `models/` 前缀 + preview 日期
    let g = resolve_across_sources(
        &sources,
        "gemini",
        "models/gemini-2.5-pro-preview-06-05",
        Some("https://generativelanguage.googleapis.com/v1beta"),
    )
    .expect("matched gemini");
    assert_eq!(g.pricing.input, 1.25);

    // 3. OpenRouter 供应商走 openrouter 源的精确网关价
    let or = resolve_across_sources(
        &sources,
        "openrouter",
        "anthropic/claude-sonnet-4.5",
        Some("https://openrouter.ai/api/v1"),
    )
    .expect("matched openrouter");
    assert_eq!(or.source, "openrouter");
    assert_eq!(or.pricing.input, 3.3);

    // 4. `:free` 变体绝不误匹配收费模型，收费模型也不被 `:free` 覆盖
    let free = resolve_across_sources(
        &sources,
        "openrouter",
        "deepseek/deepseek-r1:free",
        Some("https://openrouter.ai/api/v1"),
    )
    .expect("matched free");
    assert_eq!(free.pricing.input, 0.0);
    let paid = resolve_across_sources(
        &sources,
        "relay",
        "deepseek-r1",
        Some("https://relay.example.com/v1"),
    )
    .expect("matched paid deepseek-r1");
    assert_eq!(paid.pricing.input, 0.55);

    // 5. 防止子串误匹配：`gpt-5-unknown` 不能误匹配成 `gpt-5`
    assert!(
        resolve_across_sources(
            &sources,
            "openai",
            "gpt-5-unknown",
            Some("https://api.openai.com/v1")
        )
        .is_none()
    );

    // 6. 本地端点（如本地反代）同样正常参与在线定价匹配
    let local_proxy = resolve_across_sources(
        &sources,
        "custom-local",
        "gpt-5",
        Some("http://localhost:8000/v1"),
    )
    .expect("matched gpt-5 via localhost proxy");
    assert_eq!(local_proxy.pricing.input, 1.25);

    let loopback = resolve_across_sources(
        &sources,
        "ollama",
        "gpt-5",
        Some("http://127.0.0.1:11434/v1"),
    )
    .expect("matched gpt-5 via loopback endpoint");
    assert_eq!(loopback.pricing.input, 1.25);
}

#[tokio::test]
async fn refresh_persists_cache_supports_etag_304_and_keeps_stale_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;

    // 首次请求返回 200 + ETag
    Mock::given(method("GET"))
        .and(path("/models-dev.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"v1\"")
                .set_body_json(json!({
                    "openai": {
                        "models": {
                            "gpt-5.4": { "cost": { "input": 2.5, "output": 15.0, "cache_read": 0.25 } }
                        }
                    }
                })),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;

    // 第二次请求携带 If-None-Match: "v1" 返回 304 Not Modified
    Mock::given(method("GET"))
        .and(path("/models-dev.json"))
        .and(header("if-none-match", "\"v1\""))
        .respond_with(ResponseTemplate::new(304).insert_header("etag", "\"v1\""))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    // 第三次请求模拟 503 故障
    Mock::given(method("GET"))
        .and(path("/models-dev.json"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let url = format!("{}/models-dev.json", server.uri());
    let config_toml = format!(
        r#"
[models.pricing]
auto = true
refresh_interval_hours = 24
sources = ["{url}"]

[providers.openai]
api = "openai_responses"
base_url = "https://api.openai.com/v1"
api_key = "test"

[providers.openai.models."gpt-5.4"]
"#
    );
    std::fs::write(dir.path().join("config.toml"), config_toml).unwrap();
    let boot = crate::CoreConfig {
        home: dir.path().to_path_buf(),
        cwd: dir.path().to_path_buf(),
        user_home: Some(dir.path().to_path_buf()),
        ..crate::CoreConfig::default()
    };
    let resolved = ResolvedConfig::load(&boot).unwrap();

    let service = PricingService::load(dir.path());
    let st1 = service.refresh_manual(&resolved, None).await.unwrap();
    assert_eq!(st1.total_models, 1);
    assert_eq!(st1.matched_models, 1);
    assert_eq!(st1.configured_models, 1);
    assert_eq!(st1.sources[0].status, "ok");

    // 验证磁盘缓存持久化：重新构造 PricingService 无需网络即可直接匹配
    let reloaded = PricingService::load(dir.path());
    let (price, origin) = reloaded.resolve_effective(
        &resolved.pricing,
        None,
        "openai",
        "gpt-5.4",
        Some("https://api.openai.com/v1"),
    );
    assert_eq!(price.unwrap().input, 2.5);
    assert!(matches!(origin, Some(PricingOrigin::Auto { .. })));

    // 刷新期未到时 refresh_if_due 应跳过网络请求
    assert!(reloaded.refresh_if_due(&resolved).await.is_none());

    // 第二次手动刷新走 If-None-Match → 304 Not Modified
    let st2 = reloaded.refresh_manual(&resolved, None).await.unwrap();
    assert_eq!(st2.sources[0].status, "not_modified");
    assert_eq!(st2.sources[0].model_count, 1);

    // 第三次手动刷新遇到 503：上报错误但保留旧缓存价格
    let st3 = reloaded.refresh_manual(&resolved, None).await.unwrap();
    assert_eq!(st3.sources[0].status, "error");
    assert!(st3.sources[0].error.is_some());
    assert_eq!(st3.sources[0].model_count, 1);
    assert_eq!(st3.matched_models, 1);
}

#[tokio::test]
async fn core_rpc_auto_sync_manual_override_and_broadcast() {
    use crate::{Core, CoreConfig};
    use moc_protocol::methods::{
        ConfigAction, ConfigGet, ConfigGetParams, ConfigManage, ConfigReply, PricingOrigin,
        PricingUpdated,
    };
    use moc_protocol::{ClientBuilder, ClientInfo, Server, transport};
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/feed.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "openai": {
                "models": {
                    "gpt-5.4": { "cost": { "input": 2.5, "output": 15.0, "cache_read": 0.25 } }
                }
            },
            "anthropic": {
                "models": {
                    "claude-sonnet-4-5": { "cost": { "input": 3.0, "output": 15.0 } }
                }
            }
        })))
        .mount(&server)
        .await;

    let url = format!("{}/feed.json", server.uri());
    let config_toml = format!(
        r#"
[models.pricing]
auto = true
refresh_interval_hours = 24
sources = ["{url}"]

[providers.openai]
api = "openai_responses"
base_url = "https://api.openai.com/v1"
api_key = "test"

[providers.openai.models."gpt-5.4"]

[providers.anthropic]
api = "anthropic_messages"
base_url = "https://api.anthropic.com"
api_key = "test"

[providers.anthropic.models."claude-sonnet-4-5"]
pricing = {{ input = 9.0, output = 27.0 }}
"#
    );
    std::fs::write(dir.path().join("config.toml"), config_toml).unwrap();

    let boot = CoreConfig {
        home: dir.path().to_path_buf(),
        cwd: cwd.clone(),
        user_home: Some(dir.path().to_path_buf()),
        session_dir: Some(dir.path().join("sessions")),
        ..CoreConfig::default()
    };
    let core =
        Core::new_with_sandbox_support(boot, crate::sandbox::SandboxSupport::full_only()).unwrap();

    let rpc_server = Server::new((*core).clone());
    let (server_side, client_side) = transport::duplex(65536);
    let _conn = rpc_server.spawn(server_side);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "pricing-e2e".into(),
        version: "1".into(),
        frontend: "test".into(),
    })
    .on_notification::<PricingUpdated, _, _>(move |status, _| {
        let _ = tx.send(status);
        async {}
    })
    .connect(client_side)
    .await
    .unwrap();

    // 1. 启动后台自动更新：到期立即同步并向已连接前端广播 PricingUpdated
    core.start_pricing_sync();
    let pushed = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("后台自动同步应在超时前推送 PricingUpdated")
        .expect("通知通道保持开启");
    assert_eq!(pushed.total_models, 2);
    assert_eq!(pushed.matched_models, 2);
    assert_eq!(pushed.configured_models, 2);

    // 2. config/get 返回自动匹配价与手动覆盖价（手动优先且带 Manual 来源）
    let cfg = client
        .call::<ConfigGet>(ConfigGetParams::default())
        .await
        .unwrap();
    let gpt = cfg
        .models
        .iter()
        .find(|m| m.id == "openai/gpt-5.4")
        .expect("openai/gpt-5.4");
    assert_eq!(gpt.pricing.expect("auto price").input, 2.5);
    assert!(matches!(
        gpt.pricing_origin,
        Some(PricingOrigin::Auto { .. })
    ));
    let claude = cfg
        .models
        .iter()
        .find(|m| m.id == "anthropic/claude-sonnet-4-5")
        .expect("anthropic/claude-sonnet-4-5");
    assert_eq!(claude.pricing.expect("manual price").input, 9.0);
    assert_eq!(claude.pricing_origin, Some(PricingOrigin::Manual));

    // 3. 手动刷新 RPC 返回最新状态并再次扇出通知
    let reply = client
        .call::<ConfigManage>(ConfigAction::RefreshPricing { source: None })
        .await
        .unwrap();
    let ConfigReply::PricingStatus(manual_status) = reply else {
        panic!("预期返回 PricingStatus");
    };
    assert_eq!(manual_status.matched_models, 2);
    let _pushed2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("手动刷新应再次推送 PricingUpdated")
        .expect("通知通道保持开启");

    core.shutdown().await;
}

#[tokio::test]
async fn suggests_variant_candidates_and_persists_aliases() {
    use crate::{Core, CoreConfig};
    use moc_protocol::ClientBuilder;
    use moc_protocol::methods::{ClientInfo, ConfigAction, ConfigManage, ConfigReply};
    use moc_protocol::{Server, transport};

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("repo");
    std::fs::create_dir_all(&cwd).unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models-dev.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "deepseek": {
                "models": {
                    "deepseek-v4.1-flash": { "cost": { "input": 0.14, "output": 0.56 } },
                    "deepseek-v4.1-flash-1017-abliterated": { "cost": { "input": 0.3, "output": 1.2 } },
                    "deepseek-v4.1-flash-fast": { "cost": { "input": 0.6, "output": 2.4 } }
                }
            },
            "anthropic": {
                "models": {
                    "claude-opus-5-5": { "cost": { "input": 4.0, "output": 20.0 } }
                }
            }
        })))
        .mount(&server)
        .await;

    let url = format!("{}/models-dev.json", server.uri());
    std::fs::write(
        dir.path().join("config.toml"),
        format!(
            r#"[models.pricing]
auto = true
refresh_interval_hours = 0
sources = ["{url}"]

[providers.cpa-cx]
api = "openai_responses"
base_url = "http://localhost:18318/v1"
api_key = "test-key"

[providers.cpa-cx.models."deepseek-v4.1-flash-wb"]
context_window = 128000
"#
        ),
    )
    .unwrap();

    let boot = CoreConfig {
        home: dir.path().to_path_buf(),
        cwd,
        user_home: Some(dir.path().to_path_buf()),
        session_dir: Some(dir.path().join("sessions")),
        ..CoreConfig::default()
    };
    let core =
        Core::new_with_sandbox_support(boot, crate::sandbox::SandboxSupport::full_only()).unwrap();
    let rpc_server = Server::new((*core).clone());
    let (server_side, client_side) = transport::duplex(65536);
    let _conn = rpc_server.spawn(server_side);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "pricing-alias".into(),
        version: "1".into(),
        frontend: "test".into(),
    })
    .connect(client_side)
    .await
    .unwrap();

    let _ = client
        .call::<ConfigManage>(ConfigAction::RefreshPricing { source: None })
        .await
        .unwrap();

    // 1. 变种后缀 `-wb` 不静默误匹配，但 status 自动推荐基准版排第 1
    let ConfigReply::PricingStatus(status) = client
        .call::<ConfigManage>(ConfigAction::PricingStatus)
        .await
        .unwrap()
    else {
        panic!("预期返回 PricingStatus");
    };
    assert_eq!(status.matched_models, 0);
    assert_eq!(status.unpriced_models.len(), 1);
    assert_eq!(
        status.unpriced_models[0].model_id,
        "cpa-cx/deepseek-v4.1-flash-wb"
    );
    assert_eq!(
        status.unpriced_models[0].suggestions[0].target,
        "deepseek/deepseek-v4.1-flash"
    );

    // 2. 关键词检索命中其他模型
    let ConfigReply::PricingSuggestions(search_hits) = client
        .call::<ConfigManage>(ConfigAction::PricingSuggest {
            model_id: "cpa-cx/deepseek-v4.1-flash-wb".into(),
            query: Some("opus".into()),
        })
        .await
        .unwrap()
    else {
        panic!("预期返回 PricingSuggestions");
    };
    assert_eq!(search_hits[0].target, "anthropic/claude-opus-5-5");

    // 3. 绑定 alias（自动剥离末尾思考等级）后立即生效并移出 unpriced_models
    let ConfigReply::PricingStatus(bound) = client
        .call::<ConfigManage>(ConfigAction::SetPricingAlias {
            model_id: "cpa-cx/deepseek-v4.1-flash-wb:high".into(),
            target: Some("deepseek/deepseek-v4.1-flash".into()),
        })
        .await
        .unwrap()
    else {
        panic!("预期返回 PricingStatus");
    };
    assert_eq!(bound.matched_models, 1);
    assert!(bound.unpriced_models.is_empty());
    assert_eq!(
        bound.aliases.get("cpa-cx/deepseek-v4.1-flash-wb"),
        Some(&"deepseek/deepseek-v4.1-flash".to_owned())
    );

    // 4. 解绑后恢复未定价
    let ConfigReply::PricingStatus(unbound) = client
        .call::<ConfigManage>(ConfigAction::SetPricingAlias {
            model_id: "cpa-cx/deepseek-v4.1-flash-wb".into(),
            target: None,
        })
        .await
        .unwrap()
    else {
        panic!("预期返回 PricingStatus");
    };
    assert_eq!(unbound.matched_models, 0);
    assert_eq!(unbound.unpriced_models.len(), 1);
    assert!(unbound.aliases.is_empty());

    core.shutdown().await;
}

#[tokio::test]
async fn partial_manual_pricing_merges_with_online_and_defaults_missing_to_zero() {
    use crate::{Core, CoreConfig};
    use moc_protocol::methods::{ClientInfo, ConfigGet, ConfigGetParams};
    use moc_protocol::{ClientBuilder, Server, transport};

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("repo");
    std::fs::create_dir_all(&cwd).unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models-dev.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "openai": {
                "models": {
                    "gpt-5.4": { "cost": { "input": 2.5, "output": 15.0, "cache_read": 0.25 } }
                }
            }
        })))
        .mount(&server)
        .await;

    let url = format!("{}/models-dev.json", server.uri());
    let config_toml = format!(
        r#"
[models.pricing]
auto = true
refresh_interval_hours = 24
sources = ["{url}"]

[providers.openai]
api = "openai_responses"
base_url = "https://api.openai.com/v1"
api_key = "test"

[providers.openai.models."gpt-5.4"]
pricing = {{ input = 1.8 }}

[providers.custom]
api = "openai_chat"
base_url = "https://custom.example/v1"
api_key = "test"

[providers.custom.models."local-model"]
pricing = {{ input = 0.5 }}
"#
    );
    std::fs::write(dir.path().join("config.toml"), config_toml).unwrap();

    let boot = CoreConfig {
        home: dir.path().to_path_buf(),
        cwd: cwd.clone(),
        user_home: Some(dir.path().to_path_buf()),
        session_dir: Some(dir.path().join("sessions")),
        ..CoreConfig::default()
    };
    let core =
        Core::new_with_sandbox_support(boot, crate::sandbox::SandboxSupport::full_only()).unwrap();
    let resolved = core.inner.config();
    core.inner
        .pricing
        .refresh_manual(&resolved, None)
        .await
        .unwrap();

    let rpc_server = Server::new((*core).clone());
    let (server_side, client_side) = transport::duplex(65536);
    let _conn = rpc_server.spawn(server_side);
    let (client, _) = ClientBuilder::new(ClientInfo {
        name: "pricing-partial".into(),
        version: "1".into(),
        frontend: "test".into(),
    })
    .connect(client_side)
    .await
    .unwrap();

    let cfg = client
        .call::<ConfigGet>(ConfigGetParams::default())
        .await
        .unwrap();

    // 命中在线目录时：仅覆写 input，其余字段继承在线价，并透传 auto_pricing 供设置页联动回显。
    let gpt = cfg
        .models
        .iter()
        .find(|m| m.id == "openai/gpt-5.4")
        .expect("openai/gpt-5.4");
    let gpt_price = gpt.pricing.expect("merged pricing");
    assert_eq!(gpt_price.input, 1.8);
    assert_eq!(gpt_price.output, 15.0);
    assert_eq!(gpt_price.cache_read, Some(0.25));
    assert_eq!(gpt.pricing_origin, Some(PricingOrigin::Manual));
    let gpt_auto = gpt.auto_pricing.expect("auto_pricing retained");
    assert_eq!(gpt_auto.input, 2.5);
    assert_eq!(gpt_auto.output, 15.0);
    assert!(matches!(
        gpt.auto_pricing_origin,
        Some(PricingOrigin::Auto { .. })
    ));

    // 未命中在线目录时：允许只写 input，未填的 output 默认为 0，缓存项保持 None。
    let local = cfg
        .models
        .iter()
        .find(|m| m.id == "custom/local-model")
        .expect("custom/local-model");
    let local_price = local.pricing.expect("single-field manual pricing");
    assert_eq!(local_price.input, 0.5);
    assert_eq!(local_price.output, 0.0);
    assert_eq!(local_price.cache_read, None);
    assert_eq!(local_price.cache_write, None);
    assert_eq!(local.pricing_origin, Some(PricingOrigin::Manual));
    assert!(local.auto_pricing.is_none());

    core.shutdown().await;
}


