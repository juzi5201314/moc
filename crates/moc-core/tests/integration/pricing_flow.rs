//! 在线模型价格目录端到端集成测试（涉及 Core RPC 广播、别名持久化与手动定价合并）。

use moc_core::{Core, CoreConfig};
use moc_protocol::methods::{
    ClientInfo, ConfigAction, ConfigGet, ConfigGetParams, ConfigManage, ConfigReply, PricingOrigin,
    PricingUpdated,
};
use moc_protocol::{ClientBuilder, Server, transport};
use serde_json::json;
use std::time::Duration;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn core_rpc_auto_sync_manual_override_and_broadcast() {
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
    let core = Core::new_with_sandbox_support(boot, moc_core::sandbox::SandboxSupport::full_only())
        .unwrap();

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
    let core = Core::new_with_sandbox_support(boot, moc_core::sandbox::SandboxSupport::full_only())
        .unwrap();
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
    let core = Core::new_with_sandbox_support(boot, moc_core::sandbox::SandboxSupport::full_only())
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

    let _ = client
        .call::<ConfigManage>(ConfigAction::RefreshPricing { source: None })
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
