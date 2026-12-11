use super::RunHandle;
use super::RunMeta;
use super::RunView;
use super::WorkflowManager;
use super::apply_terminal;
use super::list_run_metas;
use super::read_run_meta;
use super::workflow_summary;
use crate::error::CoreError;
use crate::workflow::compile::CompiledWorkflow;
use crate::workflow::engine::Engine;
use crate::workflow::engine::EngineConfig;
use crate::workflow::engine::FileJournal;
use crate::workflow::engine::RunMode;
use moc_protocol::SessionUpdate;
use moc_protocol::WorkflowRunSummary;
use moc_ptc_protocol::wire::WorkflowHostMessage;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

impl WorkflowManager {
    /// 启动 run：建元数据、spawn worker、起引擎循环。
    #[allow(clippy::too_many_arguments)]
    pub async fn launch(
        self: &Arc<Self>,
        meta: RunMeta,
        compiled: CompiledWorkflow,
        capabilities: crate::service::operation::ClientCapabilitySnapshot,
        cwd: PathBuf,
        policy: crate::sandbox::SandboxPolicy,
        cancel_parent: CancellationToken,
    ) -> Result<Arc<RunHandle>, CoreError> {
        let run_id = meta.run_id.clone();
        let dir = self.run_dir(&run_id)?;
        // 检查与注册在同一把锁内完成（此函数无 await）：并发 resume（TUI/Web/自动恢复）
        // 都通过了 prepare_resume 的磁盘检查，只有一个能启动，否则两个 worker 写同一 journal。
        let _launching = self.launch_lock.lock();
        if self
            .runs
            .lock()
            .get(&run_id)
            .is_some_and(|existing| !existing.view.lock().terminal_persisted)
        {
            return Err(CoreError::Session(format!(
                "workflow run {run_id} is already running"
            )));
        }
        if meta.mode == "resume" {
            let status = read_run_meta(&dir)?.status;
            if status != "stopped" {
                return Err(CoreError::Session(format!(
                    "run {run_id} is {status} and cannot be resumed (only stopped runs resume)"
                )));
            }
        }
        std::fs::create_dir_all(dir.join("artifacts"))
            .map_err(|e| CoreError::Session(format!("failed to create run directory: {e}")))?;
        // approve→launch 窗口内经 set_role_model 记下的覆盖合并进 meta
        // （"inherit" 表示移除该 role 的覆盖）。
        let mut meta = meta;
        if let Some(overrides) = self.pending_role_models.lock().remove(&run_id) {
            for (role, model) in overrides {
                if model == "inherit" {
                    meta.role_models.remove(&role);
                } else {
                    meta.role_models.insert(role, model);
                }
            }
        }
        // run.json 先行落盘（approve→set_role_model 窗口内磁盘必须可读）。
        std::fs::write(
            dir.join("run.json"),
            serde_json::to_vec_pretty(&meta).unwrap_or_default(),
        )
        .map_err(|e| CoreError::Session(format!("failed to write run.json: {e}")))?;
        let mode = match meta.mode.as_str() {
            "resume" => RunMode::Resume,
            "amend" => RunMode::Amend,
            _ => RunMode::Fresh,
        };
        let prior_dir = if mode == RunMode::Amend {
            meta.resumed_from
                .as_deref()
                .map(|id| self.run_dir(id))
                .transpose()?
        } else {
            None
        };
        let journal = FileJournal::open_with_prior(&dir, prior_dir.as_deref())
            .map_err(|e| CoreError::Session(format!("failed to open journal: {e}")))?;
        let ceiling = self.inner.config.read().workflow.max_concurrency_ceiling;
        let max_concurrency = if meta.max_concurrency > 0 {
            meta.max_concurrency.min(ceiling)
        } else {
            ceiling
        };
        let config = EngineConfig {
            max_concurrency,
            label: meta.title.clone(),
            mode,
            resumed_from: meta.resumed_from.clone(),
        };
        let engine = Engine::new(Box::new(journal), config);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (workflow_events, mut workflow_rx) = mpsc::unbounded_channel();
        let workflow_inner = Arc::clone(&self.inner);
        let workflow_session_id = self.session_id.clone();
        let workflow_run_id = run_id.clone();
        tokio::spawn(async move {
            while let Some(event) = workflow_rx.recv().await {
                workflow_inner.publish_session_update(
                    &workflow_session_id,
                    None,
                    SessionUpdate::Workflow {
                        run_id: workflow_run_id.clone(),
                        event,
                    },
                );
            }
        });
        let prior_reports_count = if mode == RunMode::Resume {
            meta.reports.len()
        } else {
            0
        };
        let initial_usage = if mode == RunMode::Resume && meta.usage.is_object() {
            meta.usage.clone()
        } else {
            json!({})
        };
        let handle = Arc::new(RunHandle {
            id: run_id.clone(),
            dir: dir.clone(),
            meta: Mutex::new(meta),
            view: Mutex::new(RunView {
                phases: Vec::new(),
                roles: Vec::new(),
                usage: initial_usage,
                terminal: None,
                terminal_persisted: false,
                actor_sessions: HashMap::new(),
                prior_reports_count,
                report_cursor: 0,
            }),
            engine: Mutex::new(engine),
            publish_lock: Mutex::new(()),
            cancel: cancel_parent.child_token(),
            workflow_events: Mutex::new(Some(workflow_events)),
            finished: AtomicBool::new(false),
            finish_notify: Notify::new(),
            cwd,
            capabilities,
            policy: Mutex::new(Some(policy)),
            to_worker: tx,
        });
        self.runs.lock().insert(run_id.clone(), Arc::clone(&handle));
        // 落盘到注册的窗口内经 set_role_model 记的覆盖：应用进内存 meta
        // （盘上的 run.json 已由 set_role_model 写好同值）。
        if let Some(overrides) = self.pending_role_models.lock().remove(&run_id) {
            let mut meta = handle.meta.lock();
            for (role, model) in overrides {
                if model == "inherit" {
                    meta.role_models.remove(&role);
                } else {
                    meta.role_models.insert(role, model);
                }
            }
        }
        self.emit(
            &handle,
            moc_protocol::WorkflowEvent::RunStatus {
                status: moc_protocol::WorkflowRunStatus::Running,
            },
        );
        let manager = Arc::clone(self);
        let handle2 = Arc::clone(&handle);
        self.spawn_run(Arc::clone(&handle), async move {
            if let Err(error) = manager.run_loop(&handle2, compiled, rx).await {
                manager.fail_run(&handle2, &format!("{error}"));
            }
        });
        Ok(handle)
    }

    /// 独立任务监督运行本体，正常收尾或 panic 后都移除注册并通知卸载等待者。
    pub(super) fn spawn_run(
        self: &Arc<Self>,
        handle: Arc<RunHandle>,
        body: impl std::future::Future<Output = ()> + Send + 'static,
    ) {
        let task = tokio::spawn(body);
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let _ = task.await;
            manager.close_event_dispatch(&handle);
            {
                let mut runs = manager.runs.lock();
                // resume 会复用 run_id，旧任务收尾不能移除新注册的 handle。
                if runs
                    .get(&handle.id)
                    .is_some_and(|h| Arc::ptr_eq(h, &handle))
                {
                    runs.remove(&handle.id);
                }
            }
            handle.finished.store(true, Ordering::Release);
            handle.finish_notify.notify_waiters();
        });
    }

    /// 运行中的 handle（本进程持有才算 running）。
    pub fn running(&self, run_id: &str) -> Option<Arc<RunHandle>> {
        self.runs.lock().get(run_id).cloned()
    }

    /// 本进程当前活跃运行中的 workflow run 数量。
    pub fn running_count(&self) -> u32 {
        self.runs.lock().len() as u32
    }

    /// 只读查询元数据（优先本进程，否则读磁盘），避免改写其它持租约进程的 run。
    pub fn meta(&self, run_id: &str) -> Result<RunMeta, CoreError> {
        if let Some(handle) = self.runs.lock().get(run_id) {
            return Ok(handle.meta.lock().clone());
        }
        let dir = self.run_dir(run_id)?;
        read_run_meta(&dir)
    }

    pub fn list(&self) -> Vec<WorkflowRunSummary> {
        let held = self.runs.lock();
        list_run_metas(&self.paths.workflows())
            .into_iter()
            .map(|meta| {
                if let Some(handle) = held.get(&meta.run_id) {
                    workflow_summary(&handle.meta.lock())
                } else {
                    workflow_summary(&meta)
                }
            })
            .collect()
    }

    /// 停止 run：引擎终态 + worker cancel + 进程回收。
    pub async fn stop(self: &Arc<Self>, run_id: &str) -> Result<WorkflowRunSummary, CoreError> {
        let Some(handle) = self.runs.lock().get(run_id).cloned() else {
            return Err(CoreError::Session(
                moc_i18n::t!("core.err.workflow_run_not_running", id = run_id).into_owned(),
            ));
        };
        self.cancel_run(
            &handle,
            "E_STOPPED",
            crate::workflow::engine::StopReason::User,
        );
        // 终态落盘在 run_loop 异步完成；summary 先按已记录的终态投影。
        let mut meta = handle.meta.lock().clone();
        if let Some(terminal) = handle.view.lock().terminal.clone() {
            apply_terminal(&mut meta, &terminal);
        }
        Ok(workflow_summary(&meta))
    }

    /// 会话卸载或删除前取消全部 run，等待 worker 回收与终态落盘后再释放租约。
    pub async fn shutdown(self: &Arc<Self>) {
        let handles: Vec<_> = self.runs.lock().values().cloned().collect();
        for handle in &handles {
            self.cancel_run(
                handle,
                "E_SHUTDOWN",
                crate::workflow::engine::StopReason::Interrupted,
            );
        }
        // 全部任务共用一个超时，避免单个 worker 卡死或逐个超时拖住卸载。
        let wait = async {
            for handle in handles {
                loop {
                    // 先订阅再查标志，避免漏掉唤醒；取消等待不会取走其它调用的完成信号。
                    let notified = handle.finish_notify.notified();
                    if handle.finished.load(Ordering::Acquire) {
                        break;
                    }
                    notified.await;
                }
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(5), wait)
            .await
            .is_err()
        {
            tracing::warn!("等待 workflow 收尾超时，放弃等待");
        }
    }

    fn cancel_run(
        self: &Arc<Self>,
        handle: &Arc<RunHandle>,
        code: &str,
        reason: crate::workflow::engine::StopReason,
    ) {
        let actions = handle.engine.lock().cancel_with_reason(code, reason);
        // 先发布终态再唤醒取消令牌，避免 run_loop 将主动关闭误判为 worker 崩溃。
        self.apply_actions(handle, actions);
        handle.cancel.cancel();
        let _ = handle
            .to_worker
            .send(WorkflowHostMessage::Cancel { code: code.into() });
    }

    /// `workflow_set_role_model`：run 中生效（写 meta + 同步实时视图并发射 NodeUpdated）。
    pub fn set_role_model(
        &self,
        run_id: &str,
        role_id: &str,
        model: &str,
    ) -> Result<(), CoreError> {
        let clear = model.is_empty() || model == "inherit";
        let normalized = if clear { "inherit" } else { model };
        if let Some(handle) = self.runs.lock().get(run_id).cloned() {
            let meta_snapshot = {
                let mut meta = handle.meta.lock();
                if clear {
                    meta.role_models.remove(role_id);
                } else {
                    meta.role_models
                        .insert(role_id.to_string(), model.to_string());
                }
                meta.clone()
            };
            let _ = std::fs::write(
                handle.dir.join("run.json"),
                serde_json::to_vec_pretty(&meta_snapshot).unwrap_or_default(),
            );
            // 同步更新 view.roles 中对应 role 的显示模型并广播 NodeUpdated。
            let node_event = {
                let mut view = handle.view.lock();
                let mut changed = false;
                for role in &mut view.roles {
                    if role.role_id == role_id
                        || role
                            .role_id
                            .strip_prefix(role_id)
                            .is_some_and(|rest| rest.starts_with('#'))
                    {
                        role.model = if clear { None } else { Some(model.to_string()) };
                        changed = true;
                    }
                }
                changed.then(|| super::node_update(&view)).flatten()
            };
            if let Some(event) = node_event {
                self.emit(&handle, event);
            }
            return Ok(());
        }
        let dir = self.run_dir(run_id)?;
        if let Ok(mut meta) = read_run_meta(&dir) {
            if clear {
                meta.role_models.remove(role_id);
            } else {
                meta.role_models
                    .insert(role_id.to_string(), model.to_string());
            }
            let running = meta.status == "running";
            std::fs::write(
                dir.join("run.json"),
                serde_json::to_vec_pretty(&meta).unwrap_or_default(),
            )
            .map_err(|e| CoreError::Session(format!("failed to write run.json: {e}")))?;
            // run.json 已写盘但 status 仍 running：launch 的写盘→注册窗口，
            // 覆盖要进 pending，注册后二次应用到 handle.meta。
            if running {
                self.pending_role_models
                    .lock()
                    .entry(run_id.to_string())
                    .or_default()
                    .insert(role_id.to_string(), normalized.to_string());
            }
            return Ok(());
        }
        // approve→launch 窗口：run.json 还没写但草稿已在 → 记 pending，
        // launch 落盘前合并进 meta。
        if dir.is_dir() && dir.join("script.ts").exists() {
            self.pending_role_models
                .lock()
                .entry(run_id.to_string())
                .or_default()
                .insert(role_id.to_string(), normalized.to_string());
            return Ok(());
        }
        Err(CoreError::Session(format!(
            "workflow run {run_id} not found"
        )))
    }

    /// 丢弃 run 的待合并 role 覆盖（launch 审批被 Reject 后不留孤儿条目）。
    pub fn drop_pending_role_models(&self, run_id: &str) {
        self.pending_role_models.lock().remove(run_id);
    }

    /// hole-fill 审批通过后将新增命令与 ask<T> schema 合入运行中 run 的元数据（供 resume 与运行时查阅）。
    pub fn merge_hole_plan(
        &self,
        run_id: &str,
        new_commands: &[String],
        schemas: &[(String, serde_json::Value)],
    ) {
        let Some(handle) = self.runs.lock().get(run_id).cloned() else {
            return;
        };
        let meta_snapshot = {
            let mut meta = handle.meta.lock();
            for cmd in new_commands {
                if !meta.commands.contains(cmd) {
                    meta.commands.push(cmd.clone());
                }
            }
            if !schemas.is_empty() {
                if !meta.plan.is_object() {
                    meta.plan = json!({});
                }
                let arr = meta
                    .plan
                    .as_object_mut()
                    .unwrap()
                    .entry("schemas")
                    .or_insert_with(|| json!([]));
                if let Some(list) = arr.as_array_mut() {
                    for (site_id, schema) in schemas {
                        if !list
                            .iter()
                            .any(|pair| pair.get(0).and_then(|v| v.as_str()) == Some(site_id))
                        {
                            list.push(json!([site_id, schema]));
                        }
                    }
                }
            }
            meta.clone()
        };
        let _ = std::fs::write(
            handle.dir.join("run.json"),
            serde_json::to_vec_pretty(&meta_snapshot).unwrap_or_default(),
        );
    }

    /// resume 准备：只允许 stopped run；重放的必须是当初批准的 `script.ts`（哈希校验）。
    /// 改脚本走 amend（重新审批）；无哈希的旧 run 至少不得引入审批命令集之外的 world.run。
    pub fn prepare_resume(&self, run_id: &str) -> Result<(RunMeta, CompiledWorkflow), CoreError> {
        let dir = self.run_dir(run_id)?;
        let mut meta = read_run_meta(&dir)?;
        if meta.status != "stopped" {
            return Err(CoreError::Session(format!(
                "run {run_id} is {} and cannot be resumed (only stopped runs resume)",
                meta.status
            )));
        }
        let source = std::fs::read_to_string(dir.join("script.ts"))
            .map_err(|e| CoreError::Session(format!("approved script unreadable: {e}")))?;
        if let Some(expected) = &meta.script_hash
            && *expected != super::script_digest(&source)
        {
            return Err(CoreError::Session(format!(
                "script.ts of run {run_id} no longer matches the approved script; resume only replays the approved script (submit changes with amend_workflow)"
            )));
        }
        let compiled = crate::workflow::compile::compile(
            &source,
            &crate::workflow::compile::CompileOptions::default(),
        )
        .map_err(|diags| {
            CoreError::Session(format!(
                "script no longer compiles: {}",
                diags
                    .iter()
                    .map(|d| d.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        })?;
        let approved: std::collections::BTreeSet<&String> = meta.commands.iter().collect();
        let new_commands: Vec<String> = compiled
            .plan
            .commands
            .iter()
            .map(|c| &c.command)
            .filter(|c| !approved.contains(*c))
            .cloned()
            .collect();
        if !new_commands.is_empty() {
            return Err(CoreError::Session(format!(
                "draft introduces unapproved world.run commands [{}]; use amend_workflow",
                new_commands.join(", ")
            )));
        }
        meta.status = "running".into();
        meta.stop_reason = None;
        meta.finished_at_ms = None;
        meta.error = None;
        meta.mode = "resume".into();
        // 停止时仍开着的 hole 由重跑重新打开（已填的从 journal 重放），旧条目会挡住重新宣告。
        meta.holes.clear();
        Ok((meta, compiled))
    }

    /// 填充 hole：`fill_workflow_hole` → 引擎 fill_hole → worker 回执。
    pub async fn fill_hole(
        self: &Arc<Self>,
        run_id: &str,
        name: &str,
        code: String,
    ) -> Result<(), CoreError> {
        let Some(handle) = self.runs.lock().get(run_id).cloned() else {
            return Err(CoreError::Session(format!(
                "workflow run {run_id} is not running"
            )));
        };
        // 同名 hole 的全部开放实例（并发调用同一函数）用同一体填充，与 guest 侧
        // “同站点填过即复用”的语义一致。
        let actions = {
            let mut engine = handle.engine.lock();
            let targets: Vec<(String, u32)> = {
                let meta = handle.meta.lock();
                meta.holes
                    .iter()
                    .filter(|h| h["name"].as_str() == Some(name))
                    .filter_map(|h| {
                        Some((
                            h["site_id"].as_str()?.to_string(),
                            h["ordinal"].as_u64()? as u32,
                        ))
                    })
                    .collect()
            };
            if targets.is_empty() {
                return Err(CoreError::Session(format!("hole '{name}' is not open")));
            }
            targets
                .into_iter()
                .flat_map(|(site_id, ordinal)| engine.fill_hole(&site_id, ordinal, code.clone()))
                .collect::<Vec<_>>()
        };
        self.apply_actions(&handle, actions);
        Ok(())
    }
}
