//! 全局网络设置。项目文件不得替换模型、MCP 或子进程的出口。

use moc_i18n::t;
use moc_network::Route;
use serde::Deserialize;

use crate::CoreError;

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct NetworkConfig {
    default: Option<String>,
    models: Option<String>,
    web_fetch: Option<String>,
    mcp: Option<String>,
    bash: Option<String>,
    terminal: Option<String>,
    browser: Option<String>,
    git: Option<String>,
    pricing: Option<String>,
    update: Option<String>,
    no_proxy: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub default: Route,
    pub models: Route,
    pub web_fetch: Route,
    pub mcp: Route,
    pub bash: Route,
    pub terminal: Route,
    pub browser: Route,
    pub git: Route,
    pub pricing: Route,
    pub update: Route,
}

impl NetworkConfig {
    pub(super) fn resolve(&self) -> Result<Network, CoreError> {
        if !self.no_proxy.iter().all(|entry| valid_bypass(entry)) {
            return Err(CoreError::Config(
                t!("core.config.invalid_no_proxy").into_owned(),
            ));
        }
        let bypass = self.no_proxy.join(",");
        let parse = |key: &str, raw: &str| {
            Route::parse(raw, &bypass).ok_or_else(|| {
                CoreError::Config(t!("core.config.invalid_network", key = key).into_owned())
            })
        };
        let default = parse("default", self.default.as_deref().unwrap_or("system"))?;
        let route = |key: &str, value: &Option<String>| match value.as_deref() {
            None | Some("inherit") => Ok(default.clone()),
            Some(raw) => parse(key, raw),
        };
        Ok(Network {
            models: route("models", &self.models)?,
            web_fetch: route("web_fetch", &self.web_fetch)?,
            mcp: route("mcp", &self.mcp)?,
            bash: route("bash", &self.bash)?,
            terminal: route("terminal", &self.terminal)?,
            browser: route("browser", &self.browser)?,
            git: route("git", &self.git)?,
            pricing: route("pricing", &self.pricing)?,
            update: route("update", &self.update)?,
            default,
        })
    }
}

fn valid_bypass(entry: &str) -> bool {
    use std::net::IpAddr;
    if let Some((ip, length)) = entry.split_once('/') {
        return matches!(
            (ip.parse::<IpAddr>(), length.parse::<u8>()),
            (Ok(IpAddr::V4(_)), Ok(0..=32)) | (Ok(IpAddr::V6(_)), Ok(0..=128))
        );
    }
    if entry == "*" || entry.parse::<IpAddr>().is_ok() {
        return true;
    }
    let host = entry
        .strip_prefix("*.")
        .or_else(|| entry.strip_prefix('.'))
        .unwrap_or(entry);
    host.split('.').all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
    })
}

/// 自更新不启动内核，不加载项目，更不能为此执行供应商的密钥命令。
pub fn update_route(home: &std::path::Path) -> Result<Route, CoreError> {
    let mut raw = toml::Value::Table(Default::default());
    super::merge_optional_file(&mut raw, &super::expand_home_path(home).join("config.toml"))?;
    #[derive(Deserialize)]
    struct Settings {
        #[serde(default)]
        network: NetworkConfig,
    }
    let settings: Settings = raw.try_into().map_err(|error| {
        CoreError::Config(t!("core.err.field_invalid", error = error).into_owned())
    })?;
    Ok(settings.network.resolve()?.update)
}

pub(super) fn reject_project(document: &toml::Value) -> Result<(), CoreError> {
    if document
        .get("models")
        .and_then(|m| m.get("roles"))
        .and_then(|r| r.get("approval"))
        .is_some()
    {
        return Err(CoreError::Config(
            t!("core.config.approval_global_only").into_owned(),
        ));
    }
    if document.get("network").is_some() {
        return Err(CoreError::Config(
            t!("core.config.network_global_only").into_owned(),
        ));
    }
    Ok(())
}

#[test]
fn approval_role_cannot_be_set_by_a_project() {
    let doc: toml::Value = toml::from_str("[models.roles]\napproval='none'").unwrap();
    assert!(reject_project(&doc).is_err());
}
