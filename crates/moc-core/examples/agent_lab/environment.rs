//! 只向临时 Core 注入单一供应商和模型；清单与带凭据的运行配置分开构造。
use crate::scenario::{Case, Checker, Policy};
use anyhow::{Context, Result, bail, ensure};
use moc_core::{Core, CoreConfig, ResolvedModel, sandbox::SandboxSupport};
use moc_protocol::methods::{ModelPricing, SessionPermission};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{fs, path::Path};
use toml::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub offline: bool,
    pub selector: String,
    pub protocol: String,
    pub thinking_level: String,
    pub context_window: u64,
    pub max_output_tokens: u32,
    pub parameters: serde_json::Value,
}

pub struct Environment {
    pub model: Model,
    pub pricing: Option<ModelPricing>,
    pub support: SandboxSupport,
    settings: Value,
}

pub fn require_sandbox(support: &SandboxSupport) -> Result<()> {
    let mode = SessionPermission::WorkspaceOnly;
    if !support.modes.contains(&mode) || !support.offline_modes.contains(&mode) {
        let reason = support
            .failure(mode.as_str())
            .or_else(|| support.failure("workspace-only-offline"));
        bail!(
            "本机缺少 workspace_only 或对应禁网隔离，已停止，不降级：{}",
            reason.unwrap_or("平台未提供该能力")
        );
    }
    Ok(())
}

pub fn runtime(root: &Path) -> Result<CoreConfig> {
    let cwd = root.join("work");
    let home = root.join("home");
    let user = root.join("user");
    for dir in [&cwd, &home, &user] {
        fs::create_dir(dir)?;
    }
    Ok(CoreConfig {
        cwd,
        home,
        user_home: Some(user),
        session_dir: Some(root.join("sessions")),
        ..Default::default()
    })
}

pub fn online_config(config: Option<&Path>) -> Result<Value> {
    let path = config
        .map(Path::to_owned)
        .unwrap_or_else(|| CoreConfig::default().home.join("config.toml"));
    let text = fs::read_to_string(path).context("无法读取本机 moc 配置")?;
    toml::from_str(&text).map_err(|_| anyhow::anyhow!("本机 moc 配置不是有效的 TOML"))
}

fn enabled(doc: &Value) -> bool {
    doc.get("enabled").is_none_or(|v| v.as_bool() == Some(true))
}

fn select(mut config: Value, requested: &str, policy: &Policy) -> Result<(Value, String, String)> {
    let (provider, name) = requested
        .split_once('/')
        .map_or((None, requested), |(p, m)| (Some(p), m));
    ensure!(
        !name.is_empty() && !requested.contains('+') && !requested.chars().any(char::is_whitespace),
        "需要单一模型选择器"
    );
    let providers = config
        .get_mut("providers")
        .and_then(Value::as_table_mut)
        .context("配置缺少供应商表")?;
    let mut matches = Vec::new();
    for (id, doc) in providers.iter() {
        if provider.is_some_and(|p| p != id) || !enabled(doc) {
            continue;
        }
        let Some(models) = doc.get("models").and_then(Value::as_table) else {
            continue;
        };
        // 完整选择器沿用 Core 的裸模型名优先规则。短名含等级时绝不把等级解释为模型名的一部分。
        let model = if provider.is_some() && models.contains_key(name) {
            name
        } else {
            name.rsplit_once(':').map_or(name, |(model, _)| model)
        };
        if models.get(model).is_some_and(enabled) {
            matches.push((id.clone(), model.to_owned()));
        }
    }
    ensure!(
        matches.len() == 1,
        "没有唯一启用的精确模型匹配，请核对配置并给出完整选择器"
    );
    let (id, model) = matches.pop().unwrap();
    ensure!(
        !id.is_empty() && !id.contains('/') && !id.chars().any(char::is_control),
        "非法供应商标识"
    );
    let mut doc = providers.remove(&id).unwrap();
    ensure!(
        !doc.get("api_key")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim_start().starts_with('!')),
        "评测不接受命令式凭据"
    );
    doc["models"]
        .as_table_mut()
        .unwrap()
        .retain(|key, _| key == model);
    let mut settings = Value::try_from(json!({
        "network":{"default":"direct", "models":"direct"},
        "features":{"clm":false, "ptc":false},
        "models":{"roles":{"title":"local", "explore":"none", "browser":"none"},
                  "pricing":{"auto":false,"refresh_interval_hours":0}},
        "mcp":{"enabled":false}, "plugins":{"enabled":false}, "skills":{"enabled":false},
        "context_files":{"enabled":false}, "web_fetch":{"enabled":false},
        "tools":{"browser":{"enabled":false}, "report":{"enabled":false}},
        "session":{"compress":false, "retention":{"enabled":false}},
        "sandbox":{"default_mode":"workspace_only", "on_denied":"deny", "network":false,
            "share_host_tmp":false, "share_tool_paths":false,"allow_unsandboxed":false,
            "allowed_read_dirs":[],"allowed_dirs":[],"allowed_commands":[],
            "extra_read_paths":[],"extra_write_paths":[],"deny_write_paths":[]},
        "compaction":{"enabled":false,"auto":false,"auto_continue":false,"method":"moc",
            "keep_recent_tokens":policy.keep_recent_tokens,"shake":{"enabled":false}}
    }))?;
    let table = settings.as_table_mut().unwrap();
    table.insert(
        "providers".into(),
        Value::Table([(id.clone(), doc)].into_iter().collect()),
    );
    if let Some(defaults) = config.get("defaults") {
        table.insert("defaults".into(), defaults.clone());
    }
    Ok((settings, format!("{id}/{name}"), model))
}

impl Environment {
    pub async fn prepare(
        config: Value,
        requested: &str,
        offline: bool,
        support: SandboxSupport,
        policy: &Policy,
    ) -> Result<Self> {
        require_sandbox(&support)?;
        let (mut settings, selector, id) = select(config, requested, policy)?;
        let temp = tempfile::tempdir()?;
        let core = Core::new_with_settings(
            runtime(temp.path())?,
            support.clone(),
            Some(settings.clone()),
        )
        .map_err(|_| anyhow::anyhow!("隔离配置初始化失败，请核对指定供应商、凭据和模型配置"))?;
        let selected = core.config_snapshot().resolve_model(&selector);
        core.shutdown().await;
        let Ok(model) = selected else {
            bail!("Core 无法解析指定的模型或推理等级")
        };
        ensure!(
            model.fusion.is_none()
                && !model.image_gen
                && model.capabilities.text
                && model.model_id == id
                && model.llm.model == id,
            "需要精确匹配的单一文本模型"
        );
        let level = model.thinking_level.as_str();
        ensure!(
            (selector == model.id || selector == model.selector)
                && (level == "off" || model.thinking_levels.contains(&model.thinking_level)),
            "指定推理等级不受支持，拒绝降档"
        );
        ensure!(
            model.max_output_tokens >= policy.max_output_tokens,
            "模型输出上限小于题目要求"
        );
        let doc = settings["providers"][&model.provider_id]["models"][&id]
            .as_table_mut()
            .context("模型缺少参数表")?;
        doc.insert(
            "max_output_tokens".into(),
            i64::from(policy.max_output_tokens).into(),
        );
        let llm = &model.llm;
        let request = json!({"websocket":llm.websocket, "retry":llm.retry, "timeout_secs":llm.timeout_secs,
            "connect_timeout_secs":llm.connect_timeout_secs, "max_request_bytes":model.max_request_bytes,
            "cache":format!("{:?}", model.cache), "route":"direct",
            "wire_fingerprint":crate::fingerprint(&serde_json::to_vec(&(&llm.wire, &llm.extra_body, &llm.endpoint,
                if offline { "loopback" } else { &llm.base_url }))?) });
        Ok(Self {
            pricing: manual_prices(&model),
            model: Model {
                offline,
                selector: model.selector.clone(),
                protocol: format!("{:?}", llm.protocol),
                thinking_level: level.to_owned(),
                context_window: model.context_window,
                max_output_tokens: policy.max_output_tokens,
                parameters: request,
            },
            settings,
            support,
        })
    }

    pub fn settings(&self, case: &Case, work: &Path) -> Result<Value> {
        let mut settings = self.settings.clone();
        settings["sandbox"]["deny_write_paths"] = Value::try_from([work.join(".moc")])?;
        settings["compaction"]["enabled"] = (case.checker == Checker::Decision).into();
        Ok(settings)
    }
}

fn manual_prices(model: &ResolvedModel) -> Option<ModelPricing> {
    let price = model.pricing.as_ref()?;
    let rates = [
        price.input?,
        price.output?,
        price.cache_read?,
        price.cache_write?,
    ];
    rates
        .iter()
        .all(|x| x.is_finite() && *x >= 0.)
        .then_some(ModelPricing {
            input: rates[0],
            output: rates[1],
            cache_read: price.cache_read,
            cache_write: price.cache_write,
        })
}
