use super::CallContext;
use super::HostBridge;
use super::PersistenceOp;
use super::PluginHost;
use super::ToolResult;
use super::bridge::host_reply;
use super::bridge::next_request;
use super::bridge::request_persistence;
use super::results::interpret_tool_result;
use crate::error::PluginError;
use crate::error::Result;
use crate::runtime::CallOp;
use crate::runtime::CallRequest;
use crate::runtime::HostOperation;
use crate::runtime::HostRequest;
use moc_i18n::t;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

impl PluginHost {
    /// 调用一个插件工具。
    #[inline(never)]
    pub fn call_tool<'a>(
        &'a self,
        name: &'a str,
        args: Value,
        context: &'a CallContext,
        bridge: Arc<dyn HostBridge>,
    ) -> Pin<Box<dyn Future<Output = Result<ToolResult>> + Send + 'a>> {
        Box::pin(async move {
            let (index, parameters) = self
                .tools
                .get(name)
                .map(|(index, declaration)| (*index, declaration.parameters.clone()))
                .ok_or_else(|| {
                    PluginError::new(
                        "E_PLUGIN_TOOL",
                        t!("plugin.err.tool_not_found", name = name).into_owned(),
                    )
                })?;
            // 文档承诺 `run` 收到的是按 schema 校验过的对象：在跨线程之前就把错误回给模型。
            crate::schema::validate(&parameters, &args).map_err(|error| {
                PluginError::new(
                    "E_PLUGIN_ARGUMENTS",
                    t!("plugin.err.args_schema", name = name, error = error).into_owned(),
                )
            })?;
            let value = self
                .invoke(
                    index,
                    CallOp::Tool,
                    serde_json::json!({"name": name, "args": args}),
                    context,
                    true,
                    Some(bridge),
                )
                .await?;
            Ok(interpret_tool_result(value))
        })
    }

    /// 执行插件斜杠命令，返回给前端显示的文本。
    #[inline(never)]
    pub fn run_command<'a>(
        &'a self,
        name: &'a str,
        args: &'a str,
        context: &'a CallContext,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        Box::pin(async move {
            let index = self
                .commands
                .get(name)
                .map(|(index, _)| *index)
                .ok_or_else(|| {
                    PluginError::new(
                        "E_PLUGIN_COMMAND",
                        t!("plugin.err.command_not_found", name = name).into_owned(),
                    )
                })?;
            let value = self
                .invoke(
                    index,
                    CallOp::Command,
                    serde_json::json!({"name": name, "args": args}),
                    context,
                    false,
                    None,
                )
                .await?;
            Ok(match value {
                Value::String(text) => text,
                Value::Null => String::new(),
                other => other.to_string(),
            })
        })
    }

    /// 串行调用一个插件；超时或线程退出后本进程内禁用该插件。
    pub(super) async fn invoke(
        &self,
        index: usize,
        op: CallOp,
        payload: Value,
        context: &CallContext,
        tools_allowed: bool,
        bridge: Option<Arc<dyn HostBridge>>,
    ) -> Result<Value> {
        self.invoke_context(
            index,
            op,
            payload,
            Some(context),
            tools_allowed,
            bridge,
            self.call_timeout,
        )
        .await
    }

    /// 装箱隔离调用状态机，避免在各 hook 与 `moc-core` 侧重复展开。
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn invoke_context<'a>(
        &'a self,
        index: usize,
        op: CallOp,
        payload: Value,
        context: Option<&'a CallContext>,
        tools_allowed: bool,
        bridge: Option<Arc<dyn HostBridge>>,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>> {
        Box::pin(self.invoke_context_inner(
            index,
            op,
            payload,
            context,
            tools_allowed,
            bridge,
            timeout,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn invoke_context_inner(
        &self,
        index: usize,
        op: CallOp,
        payload: Value,
        context: Option<&CallContext>,
        tools_allowed: bool,
        bridge: Option<Arc<dyn HostBridge>>,
        timeout: Duration,
    ) -> Result<Value> {
        let plugin = &self.plugins[index];
        let started = std::time::Instant::now();
        if let Some(failure) = plugin.failure.lock().as_ref() {
            return Err(PluginError::disabled(&plugin.name, failure));
        }
        if let Some(persistence) = &self.persistence {
            let validation = tokio::time::timeout(
                timeout,
                request_persistence(
                    persistence.as_ref(),
                    &plugin.name,
                    &plugin.config_path,
                    context,
                    &plugin.descriptor.configs,
                    PersistenceOp::ConfigSnapshot,
                ),
            )
            .await
            .unwrap_or_else(|_| {
                Err(PluginError::new(
                    "E_PLUGIN_TIMEOUT",
                    t!("plugin.err.config_read_timeout"),
                ))
            });
            if let Err(error) = validation {
                return Err(self.fail(index, error));
            }
        }
        let timeout = timeout.saturating_sub(started.elapsed());
        if timeout.is_zero() {
            return Err(self.fail(
                index,
                PluginError::new("E_PLUGIN_TIMEOUT", t!("plugin.err.budget_exhausted")),
            ));
        }
        let (host_tx, mut host_rx) = {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            (Some(tx), Some(rx))
        };
        let (reply, mut receiver) = tokio::sync::oneshot::channel();
        let submitted = {
            // 只在提交请求时持锁：等待结果期间不占着 worker 槽，超时路径才能把它摘掉。
            let worker = plugin.worker.lock();
            let Some(worker) = worker.as_ref() else {
                return Err(PluginError::new(
                    "E_PLUGIN_CRASH",
                    t!("plugin.err.thread_not_running", name = plugin.name.as_str()).into_owned(),
                ));
            };
            worker.call(CallRequest {
                op,
                payload,
                context: context
                    .map(CallContext::json)
                    .unwrap_or_else(|| "null".into()),
                tools_allowed,
                deadline: std::time::Instant::now() + timeout,
                host_tx,
                reply,
            })
        };
        submitted.map_err(|error| self.fail(index, error))?;
        let deadline = tokio::time::Instant::now() + timeout;
        // 工具任务随调用取消而中止；持久化任务单独保存，丢弃句柄时继续写完，
        // 避免取消或超时打断临时文件写入、留下未 rename 的状态文件。
        let mut host_tasks = tokio::task::JoinSet::new();
        let mut persistence_task: Option<tokio::task::JoinHandle<Result<Value>>> = None;
        let mut pending_reply: Option<std::sync::mpsc::Sender<Result<Value>>> = None;
        let mut waiting_on_host = false;
        let mut waiting_on_persistence = false;
        loop {
            tokio::select! {
                biased;
                result = &mut receiver => {
                    break match result {
                        Ok(Err(error)) if error.code == "E_PLUGIN_TIMEOUT" && waiting_on_host && !waiting_on_persistence => Err(error),
                        Ok(Err(error)) => Err(self.fail(index, error)),
                        Ok(Ok(value)) => Ok(value),
                        Err(_) => Err(self.fail(
                            index,
                            PluginError::new(
                                "E_PLUGIN_CRASH",
                                t!("plugin.err.thread_gone", name = plugin.name.as_str())
                                    .into_owned(),
                            ),
                        )),
                    };
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let elapsed = self.call_timeout.as_millis();
                    break if waiting_on_host && !waiting_on_persistence {
                        // 插件线程此刻在等宿主的回包，它的 tools.call 也因为同一个
                        // deadline 抛了错：这条路径不算插件跑飞，不毒化它。
                        // 接收端最多保留 call_timeout（至少 1 秒），供 JS 完成 catch/finally；
                        // 超出清理预算后关闭接收端，触发中断并让 worker 退出，按跑飞处理。
                        let cleanup_timeout = self.call_timeout.max(Duration::from_secs(1));
                        tokio::spawn(async move {
                            let _ = tokio::time::timeout(cleanup_timeout, receiver).await;
                        });
                        Err(PluginError::new(
                            "E_PLUGIN_TIMEOUT",
                            t!(
                                "plugin.err.waiting_host_tool",
                                name = plugin.name.as_str(),
                                elapsed = elapsed
                            )
                            .into_owned(),
                        ))
                    } else {
                        if let Some(worker) = plugin.worker.lock().as_ref() {
                            worker.interrupt();
                        }
                        Err(self.fail(
                            index,
                            PluginError::new(
                                "E_PLUGIN_TIMEOUT",
                                t!(
                                    "plugin.err.plugin_timed_out",
                                    name = plugin.name.as_str(),
                                    elapsed = elapsed
                                )
                                .into_owned(),
                            ),
                        ))
                    };
                }
                request = next_request(&mut host_rx), if !waiting_on_host => {
                    let Some(request) = request else {
                        // 桥已关闭：不再轮询，等最终结果。
                        host_rx = None;
                        continue;
                    };
                    let HostRequest { operation, reply } = request;
                    waiting_on_persistence = matches!(&operation, HostOperation::Persistence(_));
                    waiting_on_host = true;
                    pending_reply = Some(reply);
                    match operation {
                        HostOperation::Tool { name, args } => {
                            let bridge = bridge.clone();
                            host_tasks.spawn(async move {
                                let bridge = bridge.ok_or_else(|| PluginError::new("E_PLUGIN_TOOLS_UNAVAILABLE", t!("plugin.err.tools_bridge_unavailable")))?;
                                let result = bridge.call_tool(name, args).await?;
                                Ok(serde_json::json!({"content":result.content,"structuredContent":result.structured,"isError":result.is_error}))
                            });
                        }
                        HostOperation::Persistence(op) => {
                            let persistence = self.persistence.clone();
                            let name = plugin.name.clone();
                            let path = plugin.config_path.clone();
                            let fields = plugin.descriptor.configs.clone();
                            let context = context.cloned();
                            persistence_task = Some(tokio::spawn(async move {
                                let bridge = persistence.ok_or_else(|| PluginError::new("E_PLUGIN_STATE", t!("plugin.err.persistence_unavailable")))?;
                                request_persistence(bridge.as_ref(), &name, &path, context.as_ref(), &fields, op).await
                            }));
                        }
                    }
                }
                reply = host_reply(&mut host_tasks, &mut persistence_task) => {
                    waiting_on_host = false;
                    if let Some(sender) = pending_reply.take() {
                        let _ = sender.send(reply);
                    }
                }
            }
        }
    }

    /// 记录运行期失败：禁用插件、发一条通知，并丢掉线程句柄，让它的 Runtime 随线程退出而释放。
    ///
    /// 只有第一次失败会通知：`failure` 一旦写入，后续调用在 [`Self::invoke_context`] 入口
    /// 就被挡掉，不会再走到这里。
    pub(super) fn fail(&self, index: usize, error: PluginError) -> PluginError {
        let plugin = &self.plugins[index];
        let (first, recorded) = {
            let mut slot = plugin.failure.lock();
            match slot.as_ref() {
                Some(first) => (first.clone(), false),
                None => {
                    *slot = Some(error.clone());
                    (error, true)
                }
            }
        };
        if recorded {
            plugin.worker.lock().take();
            self.notify(&plugin.name, &first);
        }
        first
    }
}
