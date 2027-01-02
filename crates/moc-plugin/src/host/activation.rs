use super::PersistenceBridge;
use super::Plugin;
use super::PluginHost;
use super::Settings;
use super::inventory::PluginInventory;
use super::inventory::scan_inventory;
use crate::descriptor::CommandDecl;
use crate::descriptor::Descriptor;
use crate::descriptor::ToolDecl;
use crate::discovery::Discovered;
use crate::error::PluginError;
use crate::manifest::Manifest;
use crate::runtime::CallOp;
use crate::runtime::Limits;
use crate::runtime::spawn_unactivated;
use moc_i18n::t;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub(super) enum InventorySource<'a> {
    Scan { cwd: &'a Path, home: &'a Path },
    Precomputed(PluginInventory),
}

impl PluginHost {
    /// 发现并加载一个工作目录下的全部插件。加载失败只影响该插件本身。
    ///
    /// `reserved` 是宿主已有的工具名（内置工具）；撞名的插件工具会被忽略并告警，
    /// 否则重名会让整轮提示的工具目录构建失败。
    #[inline(never)]
    pub fn start<'a>(
        cwd: &'a Path,
        home: &'a Path,
        settings: &'a Settings,
        reserved: &'a [&'a str],
    ) -> Pin<Box<dyn Future<Output = Arc<Self>> + Send + 'a>> {
        Self::start_inner(
            InventorySource::Scan { cwd, home },
            settings,
            reserved,
            None,
        )
    }

    #[inline(never)]
    pub fn start_with_persistence<'a>(
        cwd: &'a Path,
        home: &'a Path,
        settings: &'a Settings,
        reserved: &'a [&'a str],
        persistence: Arc<dyn PersistenceBridge>,
    ) -> Pin<Box<dyn Future<Output = Arc<Self>> + Send + 'a>> {
        Self::start_inner(
            InventorySource::Scan { cwd, home },
            settings,
            reserved,
            Some(persistence),
        )
    }

    /// 使用预先扫描好的目录发现结果与指纹启动宿主，避免缓存未命中时重复扫描磁盘。
    #[inline(never)]
    pub fn start_with_inventory<'a>(
        settings: &'a Settings,
        reserved: &'a [&'a str],
        persistence: Option<Arc<dyn PersistenceBridge>>,
        inventory: PluginInventory,
    ) -> Pin<Box<dyn Future<Output = Arc<Self>> + Send + 'a>> {
        Self::start_inner(
            InventorySource::Precomputed(inventory),
            settings,
            reserved,
            persistence,
        )
    }

    /// 装箱隔离异步状态机，避免 `moc-core` 跨 crate 重复实例化插件加载状态机。
    #[inline(never)]
    pub(super) fn start_inner<'a>(
        source: InventorySource<'a>,
        settings: &'a Settings,
        reserved: &'a [&'a str],
        persistence: Option<Arc<dyn PersistenceBridge>>,
    ) -> Pin<Box<dyn Future<Output = Arc<Self>> + Send + 'a>> {
        Box::pin(async move {
            let PluginInventory { discovered, stamp } = match source {
                InventorySource::Scan { cwd, home } => {
                    scan_inventory(cwd.to_path_buf(), home.to_path_buf(), settings.clone()).await
                }
                InventorySource::Precomputed(inventory) => inventory,
            };

            // 1. 在阻塞线程池上按发现优先级顺序读取清单并应用 max_plugins / disable / 重名去重规则。
            let accepted: Vec<(Discovered, Manifest)> = if discovered.is_empty() {
                Vec::new()
            } else {
                let max_plugins = settings.max_plugins;
                let disable = settings.disable.clone();
                tokio::task::spawn_blocking(move || {
                    let mut accepted = Vec::new();
                    let mut seen_names = HashSet::new();
                    for candidate in discovered {
                        if accepted.len() >= max_plugins {
                            tracing::warn!(
                                "插件数量达到 [plugins] max_plugins={}，其余目录已忽略",
                                max_plugins
                            );
                            break;
                        }
                        let manifest = match Manifest::load(&candidate.dir) {
                            Ok(manifest) => manifest,
                            Err(error) => {
                                tracing::warn!(
                                    "跳过插件目录 {}（{}）：{error}",
                                    candidate.dir.display(),
                                    candidate.dir_name
                                );
                                continue;
                            }
                        };
                        if disable.iter().any(|name| name == &manifest.name) {
                            continue;
                        }
                        if !seen_names.insert(manifest.name.clone()) {
                            tracing::warn!(
                                "插件 `{}` 重复（{}），保留更高优先级者",
                                manifest.name,
                                candidate.source
                            );
                            continue;
                        }
                        accepted.push((candidate, manifest));
                    }
                    accepted
                })
                .await
                .unwrap_or_default()
            };

            // 2. 并发拉起各插件 worker 并等待模块求值完成，分别记录各自的实际加载耗时。
            let limits = Limits {
                memory_limit_bytes: settings.memory_limit_bytes,
                call_timeout: settings.call_timeout,
                load_timeout: settings.load_timeout,
            };
            let mut spawned = Vec::with_capacity(accepted.len());
            let mut load_set = tokio::task::JoinSet::new();
            for (slot, (candidate, manifest)) in accepted.into_iter().enumerate() {
                let entry = manifest.entry(&candidate.dir);
                let load_started = std::time::Instant::now();
                let (worker, ready) =
                    spawn_unactivated(manifest.name.clone(), candidate.dir.clone(), entry, limits);
                spawned.push((candidate, manifest, worker));
                load_set.spawn(async move {
                    // 线程可能在报告结果前就没了（例如 C 层 abort 之前的 unwind）：当作加载失败。
                    let loaded = match ready.await {
                        Ok(result) => result,
                        Err(_) => Err(PluginError::new(
                            "E_PLUGIN_CRASH",
                            t!("plugin.err.thread_exit_early"),
                        )),
                    };
                    (slot, loaded, load_started.elapsed())
                });
            }

            let mut load_results: Vec<Option<(crate::error::Result<Descriptor>, Duration)>> =
                (0..spawned.len()).map(|_| None).collect();
            while let Some(joined) = load_set.join_next().await {
                if let Ok((slot, loaded, elapsed)) = joined {
                    load_results[slot] = Some((loaded, elapsed));
                }
            }

            // 3. 严格按发现优先级顺序归并插件、工具与命令，保证冲突取舍完全确定。
            let mut plugins: Vec<Plugin> = Vec::with_capacity(spawned.len());
            let mut tools: BTreeMap<String, (usize, ToolDecl)> = BTreeMap::new();
            let mut commands: BTreeMap<String, (usize, CommandDecl)> = BTreeMap::new();

            for ((candidate, manifest, worker), outcome) in spawned.into_iter().zip(load_results) {
                let index = plugins.len();
                let (loaded, load_elapsed) = outcome.unwrap_or_else(|| {
                    (
                        Err(PluginError::new(
                            "E_PLUGIN_CRASH",
                            t!("plugin.err.thread_exit_early"),
                        )),
                        Duration::ZERO,
                    )
                });
                match loaded {
                    Ok(mut descriptor) => {
                        if let Some(declared) = &descriptor.name
                            && declared != &manifest.name
                        {
                            tracing::warn!(
                                "插件 `{}` 的模块 name（{declared}）与清单不一致，以清单为准",
                                manifest.name
                            );
                        }
                        // 内置工具优先：重名的插件工具从声明里去掉，`plugin/list` 与实际可用一致。
                        descriptor.tools.retain(|declaration| {
                            if reserved.contains(&declaration.name.as_str()) {
                                tracing::warn!(
                                    "插件 `{}` 的工具 `{}` 与内置工具重名，已忽略",
                                    manifest.name,
                                    declaration.name
                                );
                                return false;
                            }
                            if let Some((owner, _)) = tools.get(&declaration.name) {
                                tracing::warn!(
                                    "插件 `{}` 的工具 `{}` 与插件 `{}` 重名，已忽略",
                                    manifest.name,
                                    declaration.name,
                                    plugins[*owner].name
                                );
                                return false;
                            }
                            tools.insert(declaration.name.clone(), (index, declaration.clone()));
                            true
                        });
                        for declaration in &descriptor.commands {
                            if let Some((owner, _)) = commands.get(&declaration.name) {
                                tracing::warn!(
                                    "插件 `{}` 的命令 `{}` 与插件 `{}` 重名，已忽略",
                                    manifest.name,
                                    declaration.name,
                                    plugins[*owner].name
                                );
                                continue;
                            }
                            commands.insert(declaration.name.clone(), (index, declaration.clone()));
                        }
                        plugins.push(Plugin {
                            version: manifest.version.or(descriptor.version.clone()),
                            description: manifest.description.or(descriptor.description.clone()),
                            name: manifest.name,
                            source: candidate.source,
                            dir: candidate.dir,
                            descriptor,
                            config_path: candidate.config_path,
                            activation_budget: settings.load_timeout.saturating_sub(load_elapsed),
                            worker: Mutex::new(Some(worker)),
                            failure: Mutex::new(None),
                        });
                    }
                    Err(error) => {
                        tracing::warn!(
                            "插件 `{}`（{}）加载失败：{error}",
                            manifest.name,
                            candidate.dir.display()
                        );
                        // 失败插件也进列表，便于 `plugin/list` 与 `/plugins` 暴露原因。
                        plugins.push(Plugin {
                            name: manifest.name,
                            version: manifest.version,
                            description: manifest.description,
                            source: candidate.source,
                            dir: candidate.dir,
                            descriptor: Descriptor::default(),
                            config_path: candidate.config_path,
                            activation_budget: Duration::ZERO,
                            worker: Mutex::new(None),
                            failure: Mutex::new(Some(error)),
                        });
                    }
                }
            }

            let (notices, notifications) = tokio::sync::mpsc::unbounded_channel();
            let host = Arc::new(Self {
                plugins,
                tools,
                commands,
                max_prompt_chars: settings.max_prompt_chars,
                call_timeout: settings.call_timeout,
                stamp,
                persistence,
                notices,
                notifications: Mutex::new(Some(notifications)),
            });
            // 加载期失败的插件在宿主建好之后再通知：那时才有统一的发送端。
            for plugin in &host.plugins {
                if let Some(failure) = plugin.failure.lock().as_ref() {
                    host.notify(&plugin.name, failure);
                }
            }
            // 4. 并发执行各插件的 `activate`，冷启动延迟取决于最慢的单个插件而非总和。
            let mut activate_set = tokio::task::JoinSet::new();
            for index in 0..host.plugins.len() {
                if host.plugins[index].alive() {
                    let host = Arc::clone(&host);
                    let budget = host.plugins[index].activation_budget;
                    activate_set.spawn(async move {
                        if let Err(error) = host
                            .invoke_context(
                                index,
                                CallOp::Activate,
                                Value::Null,
                                None,
                                false,
                                None,
                                budget,
                            )
                            .await
                        {
                            host.fail(index, error);
                        }
                    });
                }
            }
            while activate_set.join_next().await.is_some() {}
            host
        })
    }
}
