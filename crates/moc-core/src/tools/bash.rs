//! bash 工具：前台、后台和 PTY 命令，输出写入有大小上限的日志。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::methods::{JobLifecycle, JobOrigin};
use serde::Deserialize;
use serde_json::Value;

use super::job::ForegroundEnd;
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, ToolOutput, schema};

mod builtin_policy;
pub(crate) use builtin_policy::{
    Suggestion as PreferBuiltinSuggestion, Verdict as PreferBuiltinVerdict,
    check as prefer_builtin_check, render as render_prefer_builtin,
};
mod exit;
pub(crate) use exit::ProcessExit;
mod group;
pub(crate) use super::job_log::JobLog;
pub(crate) use group::ProcessGroup;
pub(crate) mod guard;
pub(crate) use guard::{
    DangerFinding, DangerousGrant, GuardContext, GuardVerdict,
    evaluate_with_protected_caches as guard_command_with_protected_caches,
};
mod process;
pub(crate) mod rerun;
pub(crate) use moc_bash_guard::syntax;
pub(crate) use process::Process;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use process::attach_pty;
pub(crate) mod urlfs;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
enum BashLifecycle {
    #[default]
    Monitored,
    Persistent,
}

mod directory;
pub(crate) use directory::{has_directory_request, requested_directories};

/// 在插件改写和危险命令确认之前检查声明，改写后及重放时再按相同规则检查。
pub(crate) fn validate_scope(ctx: &ToolCtx, args: &Value) -> Result<(), ToolError> {
    if ctx.turbo.is_some()
        && (args.get("sandbox_permissions").is_some()
            || args.get("additional_directory").is_some()
            || args.get("additional_directories").is_some()
            || args["async"] == true
            || args["lifecycle"] == "persistent")
    {
        return Err(ToolError::new(
            "E_MODE",
            "Turbo requires a foreground command within the assigned workspace",
        ));
    }
    if ctx.read_only_sandbox()
        && (args.get("sandbox_permissions").is_some()
            || args
                .get("additional_directory")
                .is_some_and(|dir| dir["access"] != "read")
            || args
                .get("additional_directories")
                .and_then(Value::as_array)
                .is_some_and(|dirs| dirs.iter().any(|dir| dir["access"] != "read")))
    {
        return Err(ToolError::new(
            "E_DENIED",
            "Read-only agents cannot request a wider sandbox or writable directories. Report the command, path and reason to the parent agent.",
        ));
    }
    Ok(())
}

pub(crate) fn restrict_definition(def: &mut ToolDef) {
    let Some(properties) = def.parameters["properties"].as_object_mut() else {
        return;
    };
    properties.remove("sandbox_permissions");
    if let Some(dir) = properties.get_mut("additional_directory") {
        dir["properties"]["access"]["enum"] = serde_json::json!(["read"]);
    }
    if let Some(dirs) = properties.get_mut("additional_directories") {
        dirs["description"] = Value::from(
            "Request read access to existing directories relative to cwd, with justification.",
        );
        dirs["items"]["properties"]["access"]["enum"] = serde_json::json!(["read"]);
    }
}

/// `description` 参数的模型可见说明。
const DESCRIPTION_PARAM: &str =
    "Concise 5-10 word active-voice summary shown in the UI (e.g. \"Show working tree status\").";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashArgs {
    /// 前端卡片用的一句话说明；模型调用必须提供，用户手动执行的命令没有。
    description: Option<String>,
    command: String,
    cwd: Option<String>,
    env: Option<BTreeMap<String, String>>,
    // 由宿主注入，不能通过工具参数覆盖全局网络设置。
    #[serde(skip)]
    proxy: moc_network::Route,
    timeout_secs: Option<u64>,
    lifecycle: Option<BashLifecycle>,
    pty: Option<bool>,
    stdin: Option<String>,
    #[serde(default, rename = "async")]
    asynchronous: bool,
    /// 模型申请更宽的执行模式；必须与 `justification` 同时出现。
    sandbox_permissions: Option<moc_protocol::SessionPermission>,
    additional_directory: Option<directory::Request>,
    additional_directories: Option<Vec<directory::Request>>,
    justification: Option<String>,
    /// 只在 service/prompt/tools.rs 的 prefer_builtin 策略检查里通过 JSON 读取。
    #[serde(default)]
    #[allow(dead_code)]
    force_bash: bool,
}

fn resolve_timeout(
    args: &BashArgs,
    lifecycle: BashLifecycle,
    config: &crate::config::BashConfig,
) -> Result<Option<Duration>, ToolError> {
    if lifecycle == BashLifecycle::Persistent && !args.asynchronous {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "persistent lifecycle requires async=true",
        ));
    }
    if lifecycle == BashLifecycle::Persistent && args.timeout_secs.is_some() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "persistent lifecycle forbids timeout_secs",
        ));
    }
    if let Some(timeout) = args.timeout_secs
        && !(1..=3600).contains(&timeout)
    {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "timeout_secs must be between 1 and 3600 seconds",
        ));
    }
    Ok(match lifecycle {
        BashLifecycle::Monitored => Some(Duration::from_secs(
            args.timeout_secs
                .unwrap_or(config.monitored_timeout_secs)
                .min(config.max_timeout_secs),
        )),
        BashLifecycle::Persistent => None,
    })
}

pub(crate) fn validate_env(args: &serde_json::Value) -> Result<(), ToolError> {
    if let Some(env) = args.get("env").filter(|v| !v.is_null()) {
        let valid = env.as_object().is_some_and(|values| {
            values.iter().all(|(key, value)| {
                !key.is_empty()
                    && !key.contains(['=', '\0'])
                    && value.as_str().is_some_and(|v| !v.contains('\0'))
            })
        });
        if !valid {
            return Err(ToolError::new(
                "E_BAD_PAYLOAD",
                "Invalid Bash environment key or value",
            ));
        }
    }
    Ok(())
}
fn validate_escalation(
    args: &BashArgs,
    current: moc_protocol::SessionPermission,
) -> Result<(), ToolError> {
    match (&args.sandbox_permissions, &args.justification) {
        (None, None) => Ok(()),
        (Some(_), None) | (None, Some(_)) => Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "sandbox_permissions and justification must be provided together",
        )),
        (Some(target), Some(justification)) => {
            use moc_protocol::SessionPermission::{Full, Workspace};
            if !matches!(target, Workspace | Full) || !current.can_widen_to(*target) {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "sandbox_permissions must name workspace or full, never a narrower mode",
                ));
            }
            let justification = justification.trim();
            if justification.is_empty() {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "justification must explain why the wider mode is needed",
                ));
            }
            if justification.len() > 500 {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "justification must be at most 500 bytes",
                ));
            }
            Ok(())
        }
    }
}

/// 校验前端卡片摘要非空。
fn validate_description(args: &BashArgs) -> Result<(), ToolError> {
    if args
        .description
        .as_deref()
        .is_none_or(|description| description.trim().is_empty())
    {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "description must be a non-empty string",
        ));
    }
    Ok(())
}

/// 按当前生效的 shell 生成 bash 工具描述（模型可见，保持英文）。
pub(crate) fn description_for(shell: Option<&crate::shell::ShellChoice>) -> String {
    match shell {
        Some(shell) => format!(
            "{COMMAND_SUMMARY} The active shell is {} ({}); write {} commands. {BACKGROUND_NOTE}",
            shell.label(),
            shell.program.display(),
            crate::shell::dialect(shell),
        ),
        None => format!(
            "{COMMAND_SUMMARY} No supported shell was found on this platform. {BACKGROUND_NOTE}"
        ),
    }
}

pub struct BashTool;

impl Tool for BashTool {
    fn name(&self) -> &'static str {
        "bash"
    }
    fn description(&self) -> &'static str {
        COMMAND_SUMMARY
    }
    fn tier(&self) -> Tier {
        Tier::Exec
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        let description = description_for(crate::shell::detect());
        let directory = serde_json::json!({
            "type":"object", "additionalProperties":false,
            "description":"Request an existing directory relative to cwd with justification, before execution or after a failure. No automatic prompt is not a refusal; no repeat failure is needed.",
            "properties":{"path":{"type":"string","minLength":1},"access":{"type":"string","enum":["read","write"]}},
            "required":["path","access"],
        });
        ToolDef::new(
            "bash",
            schema(
                serde_json::json!({
                    "description":{"type":"string","description":DESCRIPTION_PARAM},
                    "command":{"type":"string"},
                    "cwd":{"type":"string"},
                    "env":{"type":"object","additionalProperties":{"type":"string"}},
                    "timeout_secs":{"type":"integer","minimum":1,"maximum":3600,"description":"Monitored jobs only. Seconds before killing the process group; omit for persistent services."},
                    "lifecycle":{"type":"string","enum":["monitored","persistent"],"description":"Default monitored. persistent requires async=true and forbids timeout_secs."},
                    "pty":{"type":"boolean"},
                    "stdin":{"type":"string"},
                    "async":{"type":"boolean"},
                    "additional_directory":directory,
                    "additional_directories":{
                        "type":"array", "items":directory, "minItems":1, "maxItems":directory::MAX,
                        "description":"Request existing directories together, relative to cwd. Write includes read. Use either directory field with justification, never with sandbox_permissions."
                    },
                    "sandbox_permissions":{
                        "type":"string",
                        "enum":["workspace","full"],
                        "description":"Request a wider mode with justification only if directory grants cannot suffice and policy permits. Requires approval."
                    },
                    "justification":{
                        "type":"string",
                        "maxLength":500,
                        "description":"Why this directory or wider mode is needed; shown to the user."
                    },
                    "force_bash":{"type":"boolean","description":"Bypass E_PREFER_BUILTIN checks for this call. Default false; set true only when no built-in tool can do the job."}
                }),
                &["description", "command"],
            ),
        )
        .with_description(description)
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            validate_scope(ctx, &args)?;
            let invocation = ctx.jobs.invocation(ctx, &args);
            let mut args: BashArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            if args.additional_directory.is_some() || args.additional_directories.is_some() {
                let policy = ctx.sandbox_policy();
                if directory::resolve(&args, &ctx.cwd)?.iter().any(|grant| {
                    policy.path_decision(&grant.directory.resolved, grant.access, true)
                        != crate::sandbox::Decision::Allow
                }) {
                    return Err(ToolError::permission_changed());
                }
            } else {
                validate_escalation(&args, ctx.permission)?;
            }
            if args.command.trim().is_empty() {
                return Err(ToolError::new("E_BAD_PAYLOAD", "command must not be empty"));
            }
            validate_description(&args)?;
            let lifecycle = args.lifecycle.unwrap_or_default();
            let timeout = resolve_timeout(&args, lifecycle, &ctx.config.tools.bash)?;
            let cwd = resolve_cwd(&ctx.cwd, args.cwd.as_deref())?;
            let _turbo_slot = if let Some(boundary) = &ctx.turbo {
                if !cwd.starts_with(&boundary.root) {
                    return Err(ToolError::new("E_BASH_CWD", "Outside the Turbo workspace"));
                }
                Some(boundary.acquire(ctx).await?)
            } else {
                None
            };
            let shell = ctx.command_shell()?;
            let job_available = !ctx.boost_foreground()
                && ctx.config.tools.job.enabled
                && ctx.catalog.scope_permits("job");
            if args.asynchronous && !job_available {
                let message = if ctx.config.tools.job.enabled {
                    "job is unavailable in this role; cannot create a background task"
                } else {
                    "job is disabled; cannot create a background task"
                };
                return Err(ToolError::new("E_TOOL_DISABLED", message));
            }
            let asynchronous = args.asynchronous;
            let permit = if asynchronous {
                Some(tokio::select! {
                    biased;
                    _ = ctx.permission_epoch.changed.cancelled() => return Err(ToolError::permission_changed()),
                    slot = ctx.jobs.reserve(&ctx.config.tools.job, &ctx.cancel) => slot?,
                })
            } else {
                None
            };
            let job_id = next_job_id(&ctx.paths, &ctx.state).await?;
            let output_path = ctx.paths.jobs().join(format!("{job_id}.log"));
            let log_capacity = match lifecycle {
                BashLifecycle::Monitored => ctx.config.tools.bash.max_output_bytes,
                BashLifecycle::Persistent => ctx.config.tools.bash.persistent_log_bytes,
            };
            let log = JobLog::create(output_path.clone(), log_capacity)
                .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?;
            let spec = super::job::JobSpec {
                invocation,
                id: job_id.clone(),
                command: args.command.clone(),
                description: args.description.clone(),
                log: log.clone(),
                lifecycle: match lifecycle {
                    BashLifecycle::Monitored => JobLifecycle::Monitored,
                    BashLifecycle::Persistent => JobLifecycle::Persistent,
                },
            };
            let limits = ctx.config.tools.bash.limits.resolve();
            let live_config = ctx.live_config();
            let wt_env = if let Some(boundary) = &ctx.turbo {
                if let Some(cache) = &boundary.cache {
                    args.env.get_or_insert_with(BTreeMap::new).insert(
                        "CARGO_TARGET_DIR".into(),
                        cache.to_string_lossy().into_owned(),
                    );
                }
                Vec::new()
            } else {
                crate::worktree::hydrate::resolve_worktree_env(&ctx.cwd, &live_config)
            };
            if !wt_env.is_empty() {
                let env_map = args.env.get_or_insert_with(BTreeMap::new);
                for (key, value) in wt_env {
                    env_map.entry(key).or_insert(value);
                }
            }
            let mut policy = ctx.sandbox_policy();
            policy.launch_epoch = Some(std::sync::Arc::clone(&ctx.permission_epoch));
            policy.cancel = Some(ctx.cancel.clone());
            args.proxy = ctx.core.config().network.bash.clone();
            let snapshot = rerun::before_launch(ctx, &args, &cwd, &shell, &policy)?;
            let process =
                Process::spawn(args, shell, cwd, timeout, log.clone(), policy, limits).await?;
            if let Some(permit) = permit {
                ctx.jobs.start_background(ctx, spec, process, permit)?;
                let uri = ctx
                    .artifact_store()
                    .uri_for_path(&output_path)
                    .map_err(|error| ToolError::new(error.code, error.message))?;
                return Ok(ToolOutcome::success(format!(
                    "Background {lifecycle:?} job {job_id} started; completion is reported automatically; log: {uri}"
                )));
            }
            let after = ctx.config.tools.bash.foreground_after_secs;
            let max_running = ctx.config.tools.job.max_running;
            // job 工具关闭或当前角色无 job 权限时模型无法管理后台任务，命令只能在前台跑完。
            let background_after = job_available.then(|| (Duration::from_secs(after), max_running));
            let mut foreground = ctx.jobs.start_foreground(ctx, spec, process)?;
            match foreground.wait(&ctx.cancel, background_after).await {
                ForegroundEnd::Backgrounded => Ok(backgrounded_outcome(ctx, &job_id, &log, after)),
                ForegroundEnd::Finished(result) => {
                    if ctx.goal_round.is_some() && log.output_elided() {
                        ctx.guard.goal_evidence.lock().interrupt();
                    }
                    let mut outcome = rerun::foreground_exit(
                        ctx,
                        snapshot,
                        output_path,
                        result?,
                        timeout.map_or(0, |value| value.as_secs()),
                    );
                    if foreground.slots_full
                        && let ToolOutput::File { suffix, .. } = &mut outcome.content
                    {
                        suffix.push_str(&format!(
                            "\n\n[jobs: still running after {after}s but all {max_running} background slots in this session were busy, so it stayed in the foreground; kill or wait for jobs you no longer need]"
                        ));
                    }
                    Ok(outcome)
                }
            }
        })
    }
}

// 保持在 PTC 工具签名截断上限（110 字符）内，确保关键约束不被 `short_description` 截掉。
const COMMAND_SUMMARY: &str =
    "Run a shell command; lifecycle=persistent requires async=true and no timeout_secs.";
/// 工具描述里关于替代工具与自动转后台的说明：模型应当预先知道适用边界和转后台时机。
const BACKGROUND_NOTE: &str = "Never use for workspace file reads, content searches, path listings, or single-file edits—call read/grep/find/edit/write directly. Long foreground commands move to background automatically after tools.bash.foreground_after_secs. Prefer narrow, non-interactive commands; start known-long runs with async=true. Reserve persistent for long-lived services.";

/// 转入后台时附在结果里的输出尾部行数。
const BACKGROUNDED_TAIL_LINES: usize = 20;

/// 前台命令转入后台时的结果：交代原因、已有输出和下一步怎样避免同样慢。
fn backgrounded_outcome(ctx: &ToolCtx, job_id: &str, log: &JobLog, after: u64) -> ToolOutcome {
    let info = ctx.jobs.info(job_id);
    let lead = match info.as_ref().map(|info| info.origin) {
        Some(JobOrigin::UserBackground) => {
            format!("The user moved this command to the background as monitored job {job_id}")
        }
        _ => format!(
            "Command was still running after {after}s and moved to the background as monitored job {job_id}"
        ),
    };
    let uri = info.map_or_else(|| log.path().display().to_string(), |info| info.log_uri);
    let (tail, elided, seen) = log
        .read_tail_and_seen(BACKGROUNDED_TAIL_LINES)
        .unwrap_or_else(|error| (format!("[E_JOB_LOG] failed to read log: {error}"), false, 0));
    // 预览尾部即「模型已见」：游标推进到 seen，之后 job wait/output 只报新输出。
    ctx.jobs.mark_output_read(job_id, seen);
    let tail = super::terminal::model_string(tail);
    let tail = if tail.trim().is_empty() {
        "(no output yet)".to_owned()
    } else if elided {
        format!("[the middle of the output was dropped]\n{tail}")
    } else {
        tail
    };
    let header = format!(
        "{lead}. Completion is reported automatically; continue other work instead of polling.\nOutput so far:\n"
    );
    let suffix = format!(
        "\nLog: {uri}\nFor routinely slow commands, narrow scope, use non-interactive flags, or start with async=true."
    );
    let content = format!("{header}{tail}{suffix}");
    if let Some(delivery) = &ctx.delivery
        && !delivery.budget.fits(&content)
    {
        let budget = delivery.budget;
        let marker = "[… earlier output omitted; read the log]\n";
        let reserve = budget.counter.count(&header)
            + budget.counter.count(&suffix)
            + budget.counter.count(marker);
        let shown = budget
            .counter
            .suffix_within_tokens(&tail, budget.tokens.saturating_sub(reserve));
        let hard = &ctx.config.tools.output;
        let shown = if content.len() > super::output::budget(hard) {
            // 不能从软预览找回硬预览已经省略的日志。
            let max = hard.tail_bytes.saturating_sub(suffix.len());
            &shown[shown.ceil_char_boundary(shown.len().saturating_sub(max))..]
        } else {
            shown
        };
        delivery.stage(super::output::Page {
            visible: Some(format!("{header}{marker}{shown}{suffix}")),
            ..Default::default()
        });
    }
    ToolOutcome::success(content)
}

/// 用户手动执行命令：用户输入本身就是授权，不受模型工具开关、模式限制和自动转后台影响。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_manual(
    command: String,
    cwd: PathBuf,
    paths: &crate::session::store::SessionPaths,
    state: &tokio::sync::Mutex<crate::session::state::SessionState>,
    skills: &crate::skills::SkillIndex,
    settings: &crate::ResolvedConfig,
    worktree_env: Vec<(String, String)>,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<ToolOutcome, ToolError> {
    if cancel.is_cancelled() {
        return Err(ToolError::new("E_CANCELLED", "Command cancelled"));
    }
    let config = &settings.tools.bash;
    let shell = crate::shell::resolve_configured(&config.shell)
        .map_err(|error| ToolError::new("E_BASH_SHELL", error.to_tool_message()))?;
    let policy = crate::sandbox::SandboxPolicy::full(cwd.clone());
    let command = match urlfs::prepare_for(shell.kind, paths, skills, &command)? {
        Some(prepared) => {
            if prepared.history_view {
                urlfs::refresh_history(paths, &policy)?;
            }
            prepared.command
        }
        None => command,
    };
    let job_id = next_job_id(paths, state).await?;
    let output_path = paths.jobs().join(format!("{job_id}.log"));
    let timeout = Duration::from_secs(config.monitored_timeout_secs.min(config.max_timeout_secs));
    let log = JobLog::create(output_path.clone(), config.max_output_bytes)
        .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?;
    let env = (!worktree_env.is_empty()).then(|| worktree_env.into_iter().collect());
    let args = BashArgs {
        description: None,
        command,
        cwd: None,
        env,
        proxy: settings.network.bash.clone(),
        timeout_secs: Some(timeout.as_secs()),
        lifecycle: Some(BashLifecycle::Monitored),
        pty: Some(false),
        stdin: None,
        asynchronous: false,
        sandbox_permissions: None,
        additional_directory: None,
        additional_directories: None,
        justification: None,
        force_bash: false,
    };
    // 用户手打的命令不受资源限制：输入本身即授权。
    let mut process =
        Process::spawn(args, shell, cwd.clone(), Some(timeout), log, policy, None).await?;
    tokio::select! {
        biased;
        result = &mut process.completion => Ok(exit_outcome(
            output_path,
            result?,
            timeout.as_secs(),
            moc_protocol::SessionPermission::Full,
            crate::config::OnDenied::Ask,
            true,
            false,
        )),
        _ = cancel.cancelled() => {
            process.group.terminate_graceful()?;
            process.completion.await?;
            let mut outcome = ToolOutcome::success(ToolOutput::File {
                path: output_path,
                suffix: "\n[Command cancelled]".into(),
            });
            outcome.is_error = true;
            outcome.status = Some(moc_protocol::ToolStatus::Cancelled);
            outcome.error_code = Some("E_CANCELLED".into());
            Ok(outcome)
        }
    }
}

fn exit_outcome(
    output_path: PathBuf,
    result: ProcessExit,
    timeout: u64,
    permission: moc_protocol::SessionPermission,
    on_denied: crate::config::OnDenied,
    allow_unsandboxed: bool,
    read_only: bool,
) -> ToolOutcome {
    let code = result.code();
    let mut suffix = render_exit(code.unwrap_or(0), result.timed_out, result.killed, timeout);
    result.append_sandbox(
        &mut suffix,
        permission,
        on_denied,
        allow_unsandboxed,
        read_only,
    );
    result.append_diagnostics(&mut suffix);
    let mut outcome = ToolOutcome::success(ToolOutput::File {
        path: output_path,
        suffix,
    });
    outcome.is_error = result.timed_out || result.killed || code != Some(0);
    if !result.timed_out && !result.killed {
        outcome.evidence =
            code.map(|code| Box::new(crate::session::entries::ToolEvidence::BashExit(code)));
    }
    if result.killed && !result.timed_out {
        outcome.status = Some(moc_protocol::ToolStatus::Cancelled);
    }
    outcome.error_code = if result.timed_out {
        Some("E_TIMEOUT".into())
    } else if result.killed {
        Some("E_KILLED".into())
    } else if code != Some(0) {
        Some("E_BASH_EXIT".into())
    } else {
        None
    };
    outcome
}

pub(crate) fn resolve_cwd(base: &Path, requested: Option<&str>) -> Result<PathBuf, ToolError> {
    let cwd = requested
        .map(Path::new)
        .map(|path| {
            if path.is_absolute() {
                path.to_owned()
            } else {
                base.join(path)
            }
        })
        .unwrap_or_else(|| base.to_owned());
    let canonical = std::fs::canonicalize(&cwd)
        .map_err(|error| ToolError::new("E_BASH_CWD", error.to_string()))?;
    if !canonical.is_dir() {
        return Err(ToolError::new("E_BASH_CWD", "cwd is not a directory"));
    }
    Ok(canonical)
}

async fn next_job_id(
    paths: &crate::session::store::SessionPaths,
    state: &tokio::sync::Mutex<crate::session::state::SessionState>,
) -> Result<String, ToolError> {
    let jobs = paths.jobs();
    tokio::fs::create_dir_all(&jobs)
        .await
        .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?;
    if state.lock().await.job_sequence == 0 {
        let mut files = tokio::fs::read_dir(&jobs)
            .await
            .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?;
        let mut sequence = 0;
        while let Some(file) = files
            .next_entry()
            .await
            .map_err(|error| ToolError::new("E_BASH_LOG", error.to_string()))?
        {
            let name = file.file_name();
            if let Some(number) = name
                .to_str()
                .map(|name| crate::session::packed::logical(&jobs, name))
                .and_then(|name| name.strip_prefix("job_"))
                .and_then(|name| name.strip_suffix(".log"))
                .and_then(|number| number.parse::<u64>().ok())
            {
                sequence = sequence.max(number);
            }
        }
        let mut state = state.lock().await;
        state.job_sequence = state.job_sequence.max(sequence);
    }
    loop {
        let id = {
            let mut state = state.lock().await;
            state.job_sequence = state
                .job_sequence
                .checked_add(1)
                .ok_or_else(|| ToolError::new("E_BASH_LOG", "job ID space is exhausted"))?;
            crate::ids::job_id(state.job_sequence)
        };
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(jobs.join(format!("{id}.log")))
            .await
        {
            Ok(_) => return Ok(id),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(ToolError::new("E_BASH_LOG", error.to_string())),
        }
    }
}

fn render_exit(status: i32, timed_out: bool, killed: bool, timeout: u64) -> String {
    if timed_out {
        format!("\n(killed after {timeout}s timeout)")
    } else if killed {
        "\n(killed)".into()
    } else if status != 0 {
        format!("\n(exit {status})")
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reject_invalid_environment_before_approval_without_echoing_values() {
        for (name, value) in [
            ("", "hidden"),
            ("a=b", "hidden"),
            ("a\0b", "hidden"),
            ("a", "hidden\0--bind"),
        ] {
            let args = serde_json::json!({"env": {(name): value}});
            let error = super::validate_env(&args).unwrap_err();
            assert_eq!(error.code, "E_BAD_PAYLOAD");
            assert!(!error.to_string().contains("hidden"));
        }
        super::validate_env(&serde_json::json!({"env": {"A": "", "B": "--bind=a=b"}})).unwrap();
    }
    use super::*;

    #[test]
    fn tool_definition_names_the_active_shell() {
        let definition = BashTool.def();
        let description = definition.description.expect("bash 工具必须有描述");
        let shell = crate::shell::detect().expect("测试环境必须有 shell");
        assert!(description.contains("The active shell is"));
        assert!(
            description.contains(shell.label()),
            "描述必须点名实际 shell：{description}"
        );
    }

    #[test]
    fn tool_definition_requires_a_ui_description() {
        let parameters = BashTool.def().parameters;
        assert_eq!(
            parameters["required"],
            serde_json::json!(["description", "command"])
        );
        let description = parameters["properties"]["description"]["description"]
            .as_str()
            .expect("description 参数必须有说明");
        assert!(description.contains("shown in the UI"));
        let lifecycle = parameters["properties"]["lifecycle"]["description"]
            .as_str()
            .unwrap();
        assert!(lifecycle.contains("async=true") && lifecycle.contains("timeout_secs"));
    }

    #[test]
    fn description_must_be_non_empty() {
        let args: BashArgs =
            serde_json::from_value(serde_json::json!({"description":"List files","command":"ls"}))
                .unwrap();
        assert!(validate_description(&args).is_ok());
        let args: BashArgs =
            serde_json::from_value(serde_json::json!({"description":"  ","command":"ls"})).unwrap();
        assert!(validate_description(&args).is_err());
        let args: BashArgs = serde_json::from_value(serde_json::json!({"command":"ls"})).unwrap();
        assert!(validate_description(&args).is_err());
    }

    #[test]
    fn escalation_validates_target_against_the_execution_mode() {
        let mut args = BashArgs {
            description: Some("Build the project".into()),
            command: "cargo build".into(),
            cwd: None,
            env: None,
            proxy: Default::default(),
            timeout_secs: None,
            lifecycle: None,
            pty: None,
            stdin: None,
            asynchronous: false,
            sandbox_permissions: Some(moc_protocol::SessionPermission::Full),
            additional_directory: None,
            additional_directories: None,
            justification: Some("cargo needs the network and host toolchain".into()),
            force_bash: false,
        };
        // 授权通过后执行上下文已经是目标模式；同宽必须放行，否则升级成功也会被工具拒绝。
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::Full).is_ok());
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::Workspace).is_ok());
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::WorkspaceOnly).is_ok());
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::Yolo).is_ok());
        args.sandbox_permissions = Some(moc_protocol::SessionPermission::Yolo);
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::Workspace).is_err());
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::Full).is_err());
        args.sandbox_permissions = Some(moc_protocol::SessionPermission::WorkspaceOnly);
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::Workspace).is_err());
        args.sandbox_permissions = Some(moc_protocol::SessionPermission::Workspace);
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::WorkspaceOnly).is_ok());
        args.justification = None;
        assert!(validate_escalation(&args, moc_protocol::SessionPermission::Workspace).is_err());
    }

    #[test]
    fn shell_cwd_must_exist_and_be_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        // resolve_cwd 返回规范化路径（macOS /var→/private/var），期望值同样归一化。
        assert_eq!(
            resolve_cwd(dir.path(), None).unwrap(),
            dir.path().canonicalize().unwrap()
        );
        assert!(resolve_cwd(dir.path(), Some("missing")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn termination_does_not_turn_earlier_warnings_into_escalation() {
        use std::os::unix::process::ExitStatusExt;
        for (raw, timed_out, suggest) in [
            (libc::SIGKILL, false, false),
            (137 << 8, false, false),
            (1 << 8, true, false),
            (1 << 8, false, true),
        ] {
            let exit = ProcessExit::pipe(
                std::process::ExitStatus::from_raw(raw),
                timed_out,
                "permission denied",
                true,
                true,
            );
            let outcome = exit_outcome(
                "out.log".into(),
                exit,
                10,
                moc_protocol::SessionPermission::Workspace,
                crate::config::OnDenied::Ask,
                true,
                false,
            );
            let ToolOutput::File { suffix, .. } = outcome.content else {
                unreachable!()
            };
            assert_eq!(suffix.contains("sandbox_permissions"), suggest, "{suffix}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn exit_outcome_marks_killed_as_cancelled_and_preserves_nonzero_error() {
        use std::os::unix::process::ExitStatusExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.log");

        // 主动停止（killed）落 ToolStatus::Cancelled，不落 Error。
        let mut killed = ProcessExit::pipe(
            std::process::ExitStatus::from_raw(libc::SIGTERM),
            false,
            "",
            true,
            false,
        );
        killed.killed = true;
        let outcome = exit_outcome(
            path.clone(),
            killed,
            10,
            moc_protocol::SessionPermission::Full,
            crate::config::OnDenied::Ask,
            true,
            false,
        );
        assert_eq!(outcome.status, Some(moc_protocol::ToolStatus::Cancelled));
        assert!(outcome.is_error);
        assert_eq!(outcome.error_code.as_deref(), Some("E_KILLED"));

        // 普通非零退出保持 is_error=true + E_BASH_EXIT，确保 PTC 异常控制流不断。
        let nonzero = ProcessExit::pipe(
            std::process::ExitStatus::from_raw(7 << 8),
            false,
            "",
            true,
            false,
        );
        let outcome = exit_outcome(
            path,
            nonzero,
            10,
            moc_protocol::SessionPermission::Full,
            crate::config::OnDenied::Ask,
            true,
            false,
        );
        assert_eq!(outcome.status, None);
        assert!(outcome.is_error);
        assert_eq!(outcome.error_code.as_deref(), Some("E_BASH_EXIT"));
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn lifecycle_defaults_to_monitored_and_parses_persistent() {
        let args: BashArgs = serde_json::from_value(serde_json::json!({"command":"echo ok"}))
            .expect("解析默认生命周期");
        assert_eq!(args.lifecycle.unwrap_or_default(), BashLifecycle::Monitored);
        let args: BashArgs = serde_json::from_value(
            serde_json::json!({"command":"echo ok","lifecycle":"persistent","async":true}),
        )
        .expect("解析 persistent 参数");
        assert_eq!(args.lifecycle, Some(BashLifecycle::Persistent));
        assert!(args.asynchronous);
    }

    #[test]
    fn resolve_timeout_bounds_monitored_and_rejects_invalid_combinations() {
        let config = crate::config::BashConfig::default();
        let resolve = |value: serde_json::Value| {
            let args: BashArgs = serde_json::from_value(value).expect("解析参数");
            resolve_timeout(&args, args.lifecycle.unwrap_or_default(), &config)
        };
        assert_eq!(
            resolve(serde_json::json!({"command":"echo ok"})).unwrap(),
            Some(Duration::from_secs(config.monitored_timeout_secs))
        );
        assert_eq!(
            resolve(serde_json::json!({"command":"echo ok","timeout_secs":1})).unwrap(),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            resolve(serde_json::json!({"command":"echo ok","timeout_secs":3600})).unwrap(),
            Some(Duration::from_secs(3600))
        );
        assert!(resolve(serde_json::json!({"command":"echo ok","timeout_secs":0})).is_err());
        assert!(resolve(serde_json::json!({"command":"echo ok","timeout_secs":3601})).is_err());
        assert_eq!(
            resolve(serde_json::json!({"command":"echo ok","async":true,"lifecycle":"persistent"}))
                .unwrap(),
            None
        );
        assert!(
            resolve(
                serde_json::json!({"command":"echo ok","timeout_secs":60,"async":true,"lifecycle":"persistent"})
            )
            .is_err()
        );
        assert!(
            resolve(serde_json::json!({"command":"echo ok","lifecycle":"persistent"})).is_err()
        );
    }
}
