//! 只保存显式覆盖项；提交前比对版本，避免覆盖外部编辑器的并发修改。

use super::{ResolvedConfig, catalog, is_plugin_key, merge_value};
use crate::{CoreConfig, CoreError};
use moc_i18n::t;
use moc_protocol::{ConfigScope, SettingsDocument};
use serde_json::{Value as Json, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 内置 `defaults.toml` 编译期恒定，进程内解析一次并复用，避免每次读写设置重复反序列化。
fn defaults_table() -> &'static toml::Value {
    static DEFAULTS: OnceLock<toml::Value> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        toml::from_str(include_str!("defaults.toml")).expect("内置 defaults.toml 必须合法")
    })
}

fn read_optional_toml(path: &Path) -> Result<Option<toml::Value>, CoreError> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|error| {
        CoreError::Config(
            t!(
                "core.err.read_config",
                path = path.display().to_string(),
                error = error
            )
            .into_owned(),
        )
    })?;
    parse(&text).map(Some)
}

fn read_overlays(overlays: &[PathBuf]) -> Result<Vec<toml::Value>, CoreError> {
    overlays
        .iter()
        .map(|path| {
            let text = std::fs::read_to_string(path).map_err(|error| {
                CoreError::Config(
                    t!(
                        "core.err.read_config",
                        path = path.display().to_string(),
                        error = error
                    )
                    .into_owned(),
                )
            })?;
            parse(&text)
        })
        .collect()
}

/// 读取目标范围配置文件并做旧字段归一化，不展开字段目录或合并其它层。
pub fn read_document(boot: &CoreConfig, scope: ConfigScope, cwd: &Path) -> Result<Json, CoreError> {
    let home = super::expand_home_path(&boot.home);
    let target = path(&home, cwd, scope);
    let text = contents(&target)?;
    let mut document = parse(&text)?;
    super::selection::remove_legacy_roles(&mut document);
    super::remove_deprecated_keys(&mut document);
    serde_json::to_value(document).map_err(|error| CoreError::Config(error.to_string()))
}

fn effective_project_root(cwd: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    if let Some(main_root) = crate::service::git::main_repo_root_fast(&canonical)
        && main_root != canonical
    {
        return main_root;
    }
    cwd.to_path_buf()
}

fn path(home: &Path, cwd: &Path, scope: ConfigScope) -> PathBuf {
    match scope {
        ConfigScope::Global => home.join("config.toml"),
        ConfigScope::Project => effective_project_root(cwd).join(".moc/config.toml"),
    }
}

pub(crate) fn contents(path: &Path) -> Result<String, CoreError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn revision(text: &str) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(text.as_bytes()))
}
fn parse(text: &str) -> Result<toml::Value, CoreError> {
    toml::from_str(text).map_err(|error| {
        CoreError::Config(t!("core.err.config_toml_invalid", error = error).into_owned())
    })
}

pub(crate) fn write_atomic(target: &Path, text: &str) -> Result<(), CoreError> {
    let parent = target
        .parent()
        .ok_or_else(|| CoreError::Config(t!("core.err.config_no_parent").into_owned()))?;
    let temp = parent.join(format!(".config-{}.tmp", crate::ids::entry_id()));
    let result = (|| {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, target)?;
        Ok::<(), CoreError>(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

struct MergedLayers {
    base: toml::Value,
    core_raw: toml::Value,
    effective: toml::Value,
    inherited: toml::Value,
    checked_project: Option<toml::Value>,
    effective_matches_core: bool,
}

fn build_layers(
    boot: &CoreConfig,
    scope: ConfigScope,
    cwd: &Path,
    document: &toml::Value,
    need_inherited: bool,
) -> Result<MergedLayers, CoreError> {
    let home = super::expand_home_path(&boot.home);
    let defaults = defaults_table();
    let overlays = read_overlays(&boot.overlays)?;
    let other_path = match scope {
        ConfigScope::Global => effective_project_root(cwd).join(".moc/config.toml"),
        ConfigScope::Project => home.join("config.toml"),
    };
    // 在用户主目录打开设置时，Project 路径可能和 Global 指向同一个文件。
    let same_file = other_path == path(&home, cwd, scope);
    let other_raw = if same_file && scope == ConfigScope::Global {
        None
    } else {
        read_optional_toml(&other_path)?
    };
    match scope {
        ConfigScope::Global => {
            if let Some(project) = &other_raw {
                super::network::reject_project(project)?;
            }
        }
        ConfigScope::Project if same_file => {
            if document.get("network") != other_raw.as_ref().and_then(|other| other.get("network"))
            {
                return Err(CoreError::Config(
                    t!("core.config.network_global_only").into_owned(),
                ));
            }
        }
        ConfigScope::Project => super::network::reject_project(document)?,
    }

    let mut base = defaults.clone();
    super::use_bash_rule_defaults(&mut base);
    match scope {
        ConfigScope::Global => merge_value(&mut base, document.clone()),
        ConfigScope::Project => {
            if let Some(global) = &other_raw {
                merge_value(&mut base, global.clone());
            }
        }
    }

    let mut core_raw = base.clone();
    for overlay in &overlays {
        merge_value(&mut core_raw, overlay.clone());
    }

    let checked_project = if scope == ConfigScope::Project && !overlays.is_empty() {
        let mut checked = base.clone();
        merge_value(&mut checked, document.clone());
        Some(checked)
    } else {
        None
    };

    let effective_matches_core = match scope {
        ConfigScope::Global => other_raw.is_none(),
        ConfigScope::Project => document.as_table().is_some_and(toml::map::Map::is_empty),
    };

    let effective = if effective_matches_core {
        core_raw.clone()
    } else {
        let mut merged = base.clone();
        match scope {
            ConfigScope::Global => {
                if let Some(project) = &other_raw {
                    merge_value(&mut merged, project.clone());
                }
            }
            ConfigScope::Project => merge_value(&mut merged, document.clone()),
        }
        for overlay in &overlays {
            merge_value(&mut merged, overlay.clone());
        }
        merged
    };

    let inherited = if !need_inherited {
        toml::Value::Table(Default::default())
    } else if scope == ConfigScope::Project {
        core_raw.clone()
    } else {
        let mut inherited = defaults.clone();
        if let Some(project) = &other_raw {
            merge_value(&mut inherited, project.clone());
        }
        for overlay in &overlays {
            merge_value(&mut inherited, overlay.clone());
        }
        inherited
    };

    Ok(MergedLayers {
        base,
        core_raw,
        effective,
        inherited,
        checked_project,
        effective_matches_core,
    })
}

fn build_view(
    scope: ConfigScope,
    target: &Path,
    text: &str,
    document: toml::Value,
    mut inherited: toml::Value,
    mut effective: toml::Value,
) -> Result<SettingsDocument, CoreError> {
    // 设置页面展示完整默认值，但运行时需要区分默认规则与显式配置。
    for layer in [&mut inherited, &mut effective] {
        if let Some(bash) = layer
            .get_mut("tools")
            .and_then(|t| t.get_mut("bash"))
            .and_then(toml::Value::as_table_mut)
        {
            bash.entry("deny_patterns")
                .or_insert_with(|| defaults_table()["tools"]["bash"]["deny_patterns"].clone());
        }
    }
    super::selection::remove_legacy_roles(&mut inherited);
    super::remove_deprecated_keys(&mut inherited);
    super::selection::remove_legacy_roles(&mut effective);
    super::remove_deprecated_keys(&mut effective);
    let defaults_section = effective
        .as_table()
        .and_then(|table| table.get("defaults").cloned());
    super::apply_model_defaults(&mut effective)?;
    // `apply_model_defaults` 会摘除 `[defaults]` 以满足运行时强类型解析；
    // 编辑器视图需保留 `[defaults.models]`，供 TUI / WebUI 展示与编辑通配默认规则。
    if let (Some(section), Some(table)) = (defaults_section, effective.as_table_mut()) {
        table.insert("defaults".into(), section);
    }
    let mut effective =
        serde_json::to_value(effective).map_err(|error| CoreError::Config(error.to_string()))?;
    catalog::complete_view(&mut effective);
    let mut fields = catalog::fields(&effective);
    if scope == ConfigScope::Project {
        fields.retain(|field| !field.path.first().is_some_and(|key| key == "network"));
    }
    Ok(SettingsDocument {
        path: target.to_string_lossy().into_owned(),
        revision: revision(text),
        document: serde_json::to_value(document)
            .map_err(|error| CoreError::Config(error.to_string()))?,
        fields,
        effective,
        inherited: serde_json::to_value(inherited)
            .map_err(|error| CoreError::Config(error.to_string()))?,
        defaults: serde_json::to_value(defaults_table())
            .map_err(|error| CoreError::Config(error.to_string()))?,
        provider_template: catalog::provider_template(),
        model_template: catalog::model_template(),
    })
}

pub fn inspect(
    boot: &CoreConfig,
    scope: ConfigScope,
    cwd: &Path,
) -> Result<SettingsDocument, CoreError> {
    let home = super::expand_home_path(&boot.home);
    let target = path(&home, cwd, scope);
    let text = contents(&target)?;
    let mut document = parse(&text)?;
    super::selection::remove_legacy_roles(&mut document);
    super::remove_deprecated_keys(&mut document);
    let layers = build_layers(boot, scope, cwd, &document, true)?;
    build_view(
        scope,
        &target,
        &text,
        document,
        layers.inherited,
        layers.effective,
    )
}

/// 原子保存配置后连同变更前后文档与最新视图一并返回，省去二次读盘与重复解析。
pub struct SaveOutcome {
    pub resolved: ResolvedConfig,
    pub previous_document: Json,
    pub saved_document: Json,
    pub view: SettingsDocument,
}

pub fn save(
    boot: &CoreConfig,
    scope: ConfigScope,
    cwd: &Path,
    document: Json,
    expected: &str,
) -> Result<ResolvedConfig, CoreError> {
    save_inner(
        boot,
        scope,
        cwd,
        document,
        expected,
        false,
        |_, _, _| Ok(()),
    )
    .map(|outcome| outcome.resolved)
}

/// 原子保存配置、在文件锁内执行调用方附加校验，并直接基于内存合并层生成最新 [`SettingsDocument`]。
pub fn save_with_view(
    boot: &CoreConfig,
    scope: ConfigScope,
    cwd: &Path,
    document: Json,
    expected: &str,
    validate: impl FnOnce(&Path, &Json, &Json) -> Result<(), CoreError>,
) -> Result<SaveOutcome, CoreError> {
    let outcome = save_inner(boot, scope, cwd, document, expected, true, validate)?;
    Ok(SaveOutcome {
        resolved: outcome.resolved,
        previous_document: outcome.previous_document,
        saved_document: outcome.saved_document,
        view: outcome.view.expect("build_view=true 必然生成视图"),
    })
}

struct SaveInnerOutcome {
    resolved: ResolvedConfig,
    previous_document: Json,
    saved_document: Json,
    view: Option<SettingsDocument>,
}

fn save_inner(
    boot: &CoreConfig,
    scope: ConfigScope,
    cwd: &Path,
    mut document: Json,
    expected: &str,
    with_view: bool,
    validate: impl FnOnce(&Path, &Json, &Json) -> Result<(), CoreError>,
) -> Result<SaveInnerOutcome, CoreError> {
    let home = super::expand_home_path(&boot.home);
    let target = path(&home, cwd, scope);
    let parent = target.parent().expect("配置文件父目录");
    std::fs::create_dir_all(parent)?;
    let _guard =
        crate::session::lock::SessionLockGuard::acquire(parent.join("config.lock"), "config")?;
    let previous_text = contents(&target)?;
    if revision(&previous_text) != expected {
        return Err(CoreError::Config(
            t!("core.err.config_conflict").into_owned(),
        ));
    }
    let mut previous_raw = parse(&previous_text)?;
    super::selection::remove_legacy_roles(&mut previous_raw);
    super::remove_deprecated_keys(&mut previous_raw);
    let previous_document =
        serde_json::to_value(previous_raw).map_err(|error| CoreError::Config(error.to_string()))?;

    // 先按原始输入执行插件变更校验（保留显式 null 删除语义），再清理 null 序列化为 TOML。
    validate(&target, &previous_document, &document)?;

    remove_nulls(&mut document);
    let mut parsed =
        toml::Value::try_from(&document).map_err(|error| CoreError::Config(error.to_string()))?;
    super::selection::remove_legacy_roles(&mut parsed);
    super::remove_deprecated_keys(&mut parsed);
    let text =
        toml::to_string_pretty(&parsed).map_err(|error| CoreError::Config(error.to_string()))?;
    let round_tripped = parse(&text)?;
    let saved_document = serde_json::to_value(&round_tripped)
        .map_err(|error| CoreError::Config(error.to_string()))?;

    let layers = build_layers(boot, scope, cwd, &round_tripped, with_view)?;
    if scope == ConfigScope::Global
        && previous_document.get("network") != saved_document.get("network")
    {
        moc_network::Route::refresh_system();
    }
    let user_home = boot.user_home.clone().or_else(crate::paths::home_dir);
    let boot_cwd = boot.cwd.canonicalize()?;

    // 校验编辑目标本身（仅当存在覆盖层导致 checked 与 effective 不同时才额外校验一次）。
    if let Some(checked) = layers.checked_project {
        ResolvedConfig::from_merged(
            checked,
            layers.base.clone(),
            home.clone(),
            cwd.to_owned(),
            user_home.clone(),
            boot.overlays.clone(),
        )?;
    }

    // Core 基础配置只包含全局层；当生效层与基础层完全一致时复用同一次解析，
    // 避免重复解析并重复执行 `!command` 外部密钥命令。
    let mut resolved = if layers.effective_matches_core {
        let resolved = ResolvedConfig::from_merged(
            layers.core_raw,
            layers.base,
            home,
            boot_cwd,
            user_home,
            boot.overlays.clone(),
        )?;
        super::validate_sandbox_boundaries(&resolved.sandbox, cwd, &resolved.worktree_dir)?;
        resolved
    } else {
        ResolvedConfig::from_merged(
            layers.effective.clone(),
            layers.base.clone(),
            home.clone(),
            cwd.to_owned(),
            user_home.clone(),
            boot.overlays.clone(),
        )?;
        ResolvedConfig::from_merged(
            layers.core_raw,
            layers.base,
            home,
            boot_cwd,
            user_home,
            boot.overlays.clone(),
        )?
    };
    if let Some(directory) = &boot.session_dir {
        resolved.session.dir = directory.clone();
    }
    write_atomic(&target, &text)?;
    let view = if with_view {
        Some(build_view(
            scope,
            &target,
            &text,
            round_tripped,
            layers.inherited,
            layers.effective,
        )?)
    } else {
        None
    };
    Ok(SaveInnerOutcome {
        resolved,
        previous_document,
        saved_document,
        view,
    })
}

/// 原子修改单个插件配置键，只触碰 `[plugins."插件名".config]` 命名空间。
///
/// 该接口不解析或执行其它核心配置（包括密钥命令），因此插件配置损坏时仍可修复，
/// 且不会因为插件写入错误值而让 moc 核心配置失效。
pub fn patch_plugin(
    _boot: &CoreConfig,
    config_path: &Path,
    plugin: &str,
    key: &str,
    value: Option<Json>,
) -> Result<(), CoreError> {
    if !is_plugin_key(plugin) {
        return Err(CoreError::Config(
            t!("core.err.plugin_name_invalid", name = plugin).into_owned(),
        ));
    }
    if key.is_empty() || key.len() > 256 {
        return Err(CoreError::Config(
            t!("core.err.plugin_key_len").into_owned(),
        ));
    }
    let parent = config_path
        .parent()
        .ok_or_else(|| CoreError::Config(t!("core.err.plugin_cfg_no_parent").into_owned()))?;
    std::fs::create_dir_all(parent)?;
    let _guard = crate::session::lock::SessionLockGuard::acquire(
        parent.join("config.lock"),
        "plugin-config",
    )?;
    let text = contents(config_path)?;
    let mut document = if text.trim().is_empty() {
        toml::Value::Table(toml::map::Map::new())
    } else {
        parse(&text)?
    };
    let root = document
        .as_table_mut()
        .ok_or_else(|| CoreError::Config(t!("core.err.config_root_table").into_owned()))?;
    let plugins_empty = {
        let plugins = root
            .entry("plugins")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
            .as_table_mut()
            .ok_or_else(|| CoreError::Config(t!("core.err.plugins_must_table").into_owned()))?;
        let plugin_entry = plugins
            .entry(plugin.to_owned())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if !plugin_entry.is_table() {
            return Err(CoreError::Config(
                t!("core.err.plugin_table_required", plugin = plugin).into_owned(),
            ));
        }
        let config = plugin_entry
            .as_table_mut()
            .expect("插件值已规范化为表")
            .entry("config")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if !config.is_table() {
            *config = toml::Value::Table(toml::map::Map::new());
        }
        let config = config.as_table_mut().expect("插件 config 已规范化为表");
        match value {
            Some(value) if !value.is_null() => {
                config.insert(
                    key.to_owned(),
                    toml::Value::try_from(value).map_err(|error| {
                        CoreError::Config(
                            t!("core.err.plugin_cfg_write", error = error).into_owned(),
                        )
                    })?,
                );
            }
            Some(_) | None => {
                config.remove(key);
            }
        }
        if config.is_empty() {
            plugin_entry
                .as_table_mut()
                .expect("插件值仍为表")
                .remove("config");
        }
        if plugin_entry
            .as_table()
            .is_some_and(|table| table.is_empty())
        {
            plugins.remove(plugin);
        }
        plugins.is_empty()
    };
    if plugins_empty {
        root.remove("plugins");
    }
    super::selection::remove_legacy_roles(&mut document);
    super::remove_deprecated_keys(&mut document);
    let output = toml::to_string_pretty(&document).map_err(|error| {
        CoreError::Config(t!("core.err.config_serialize", error = error).into_owned())
    })?;
    write_atomic(config_path, &output)
}

pub use moc_shared::json_merge::{merge_json, remove_nulls};

pub fn empty_document() -> Json {
    json!({})
}
