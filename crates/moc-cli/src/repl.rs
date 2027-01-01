use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use moc_core::{Core, CoreConfig, PtcWorkerCommand, resolve_models};
use moc_i18n::t;
use moc_protocol::features::FeatureStates;
use moc_protocol::methods::{
    ClientCapabilities, ClientInfo, ConfigGet, ConfigGetParams, InteractionAnswer,
    InteractionPayload, InteractionResolution, McpServerPhase, McpStatusUpdated, SessionAttach,
    SessionAttachMode, SessionAttachParams, SessionDetach, SessionDetachParams, SessionInfo,
    SessionInteractionReply, SessionInteractionReplyParams, SessionList, SessionListParams,
    SessionLoad, SessionLoadParams, SessionModelOverflowAction, SessionNew, SessionNewParams,
    SessionSetModel, SessionSetModelParams, SessionUpdate, SessionUpdateMethod,
};
use moc_protocol::{ClientBuilder, ClientHandle, RpcError, RpcErrorCode, ServerOptions};
use tokio::sync::Mutex as AsyncMutex;

use crate::args::CliArgs;
use crate::render::Renderer;

pub(crate) type Input = Arc<AsyncMutex<tokio::sync::mpsc::Receiver<std::io::Result<String>>>>;

fn input_reader() -> Input {
    let (sender, receiver) = tokio::sync::mpsc::channel(16);
    // 独立线程允许主运行时在 Ctrl+C 后退出，不等待 Tokio 的不可取消 stdin 阻塞任务。
    std::thread::spawn(move || {
        let input = std::io::stdin();
        for line in input.lock().lines() {
            if sender.blocking_send(line).is_err() {
                break;
            }
        }
    });
    Arc::new(AsyncMutex::new(receiver))
}

pub async fn run(
    args: CliArgs,
    frontend: crate::Frontend,
    web_log_path: Option<PathBuf>,
) -> anyhow::Result<Option<crate::restart::Restart>> {
    // json / stream-json 约定 stdout 始终可解析：提示前的任何失败（配置、
    // 会话建立、stdin 为空等）也落一行错误汇总；CliExit 的结果对象已在
    // finish_print 输出过，不重复。
    let early_format = (args.print && args.output_format != crate::args::OutputFormat::Text)
        .then_some(args.output_format);
    let result = run_inner(args, frontend, web_log_path).await;
    if let (Some(format), Err(error)) = (early_format, &result)
        && error.downcast_ref::<crate::CliExit>().is_none()
    {
        crate::print::emit_early_error(format, error);
    }
    result
}

async fn run_inner(
    args: CliArgs,
    frontend: crate::Frontend,
    web_log_path: Option<PathBuf>,
) -> anyhow::Result<Option<crate::restart::Restart>> {
    if frontend == crate::Frontend::Acp {
        validate_acp_args(&args)?;
    }
    let config = make_core_config(&args)?;
    if args.models {
        for model in resolve_models(&config)? {
            println!(
                "{}\t{}\t{} tokens",
                model.selector, model.display_name, model.context_window
            );
        }
        return Ok(None);
    }
    #[cfg(feature = "web")]
    if frontend == crate::Frontend::Web {
        let shared = crate::is_shared(&args, frontend);
        let mut args = args;
        let generated = args.token.as_ref().is_none_or(Option::is_none);
        if std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == crate::restart::ENTRY)
        {
            crate::restart::restore(&mut args, std::io::stdin().lock())?;
        }
        let token = match args.token {
            None => moc_web::local_token(&config.home)?,
            Some(None) => moc_web::generate_token(),
            Some(Some(token)) => token,
        };
        anyhow::ensure!(!token.is_empty(), "Web 令牌不能为空");
        let mut options = moc_web::WebOptions {
            port: args.port.unwrap_or(moc_web::DEFAULT_PORT),
            fallback: args.port.is_none(),
            cwd: config.cwd.clone(),
            token,
            open_browser: !args.no_open,
            log_path: web_log_path,
        };
        let exe = std::env::current_exe()?;
        let (port, staged, token) = if shared {
            let listener = moc_web::frontend_listener(&config.home, &mut options).await?;
            let client = crate::shared::Client::start(&config, Some(options.clone())).await?;
            moc_web::announce(&options);
            let Some(staged) = client.web(listener, web_shutdown()).await? else {
                return Ok(None);
            };
            (options.port, Some(staged), options.token)
        } else {
            let updates = Arc::new(crate::update::Service::start(
                config.home.clone(),
                exe.clone(),
            ));
            let core = start_core(config).await?;
            let token = options.token.clone();
            let result = moc_web::run(core.clone(), options, updates.clone(), web_shutdown()).await;
            core.shutdown().await;
            let Some(port) = result? else {
                return Ok(None);
            };
            (port, updates.staged.lock().take(), token)
        };
        return Ok(Some(crate::restart::Restart {
            exe,
            port,
            generated_token: generated.then_some(token),
            staged,
        }));
    }
    #[cfg(feature = "tui")]
    if frontend == crate::Frontend::Default && use_tui(&args) {
        let embedded = if crate::is_shared(&args, frontend) {
            None
        } else {
            Some(start_core(config.clone()).await?)
        };
        let host: Arc<dyn moc_shared::host::TuiHost> = if let Some(core) = &embedded {
            core.clone()
        } else {
            Arc::new(
                crate::shared::Client::start(
                    &config,
                    #[cfg(feature = "web")]
                    None,
                )
                .await?,
            )
        };
        use moc_shared::update::UpdateService;
        let updates = crate::update::Service::start(config.home, std::env::current_exe()?);
        let mut opts = tui_options(&args);
        opts.updates = Some(updates.subscribe());
        let result = tokio::select! {
            result = moc_tui::run(host, opts) => result.map(|()| None),
            _ = termination_signal() => Ok(None),
        };
        if let Some(core) = embedded {
            core.shutdown().await;
        }
        return result;
    }
    let core = start_core(config).await?;
    // SIGTERM / SIGHUP 不会走前端的正常退出路径：先把前端 future 收掉（TUI 的
    // TerminalGuard Drop 恢复终端、连接 Drop 触发收尾），再统一执行 core.shutdown()，
    // 保证 raw mode 与 MCP 子进程都不因信号退出而丢失。
    let result = tokio::select! {
        result = run_frontend(Arc::clone(&core), args, frontend, web_log_path) => result,
        // Web 自己接收退出信号，必须先回收正在运行的隧道，再关闭 Core。
        signal = termination_signal(), if frontend != crate::Frontend::Web => {
            eprintln!("{}", t!("cli.repl.signal_exit", signal = signal));
            Ok(None)
        }
    };
    core.shutdown().await;
    result
}
pub(crate) async fn start_core(config: CoreConfig) -> anyhow::Result<Arc<Core>> {
    #[cfg(any(target_os = "macos", windows))]
    tokio::task::spawn_blocking(moc_core::sandbox::detect).await?;
    let core = Core::new(config).context(t!("cli.repl.core_init_failed").to_string())?;
    // 每个 CLI 进程只启动一个内核。平台辅助命令没有会话上下文，启动时再取最新全局策略。
    let weak = Arc::downgrade(&core);
    use moc_shared::shell::ChildKind;
    ChildKind::register(move |kind, command| {
        if let Some(core) = weak.upgrade() {
            let config = core.config_snapshot();
            let route = match kind {
                ChildKind::Helper => &config.network.default,
                ChildKind::Git => &config.network.git,
                ChildKind::Browser => &config.network.browser,
                ChildKind::Shell => &config.network.bash,
            };
            route.apply(command);
        }
    });
    core.start_pricing_sync();
    // 配置语言生效：覆盖进程入口的 auto 探测，core 与前端产出的用户面消息随配置语言走。
    moc_core::i18n::init(&core.language());
    Ok(core)
}

/// `moc acp` 下没有意义的 CLI 参数：会话与提示都由 ACP 客户端驱动。
fn validate_acp_args(args: &CliArgs) -> anyhow::Result<()> {
    let mut bad = Vec::new();
    if args.prompt.is_some() {
        bad.push(t!("cli.repl.prompt_word").into_owned());
    }
    if args.resume.is_some() {
        bad.push("--resume".to_owned());
    }
    if args.continue_session {
        bad.push("--continue".to_owned());
    }
    if args.list {
        bad.push("--list".to_owned());
    }
    if args.models {
        bad.push("--models".to_owned());
    }
    if args.print {
        bad.push("--print".to_owned());
    }
    if args.repl {
        bad.push("--repl".to_owned());
    }
    if args.detail.is_some() {
        bad.push("--detail".to_owned());
    }
    if args.hide_thinking {
        bad.push("--hide-thinking".to_owned());
    }
    if args.port.is_some() || args.token.is_some() || args.no_open {
        bad.push(t!("cli.repl.web_opts").into_owned());
    }
    if args.worktree.is_some() {
        bad.push("--worktree".to_owned());
    }
    anyhow::ensure!(
        bad.is_empty(),
        "{}",
        t!(
            "cli.repl.acp_bad_args",
            args = bad.join(t!("cli.repl.arg_sep").as_ref())
        )
    );
    Ok(())
}

/// 跑选定的前端：`moc web`、`moc acp`、TUI（默认）或行式 REPL / print。
async fn run_frontend(
    core: Arc<Core>,
    args: CliArgs,
    frontend: crate::Frontend,
    web_log_path: Option<PathBuf>,
) -> anyhow::Result<Option<crate::restart::Restart>> {
    if frontend == crate::Frontend::Acp {
        #[cfg(feature = "acp")]
        {
            return moc_acp::serve(
                core,
                moc_acp::AcpOptions {
                    model: args.model.clone(),
                    engine: args.engine.into(),
                    plan: args.plan,
                },
            )
            .await
            .map(|()| None);
        }
        #[cfg(not(feature = "acp"))]
        {
            let _ = (&core, &args, &web_log_path);
            bail!("This build was compiled without the `acp` frontend feature");
        }
    }
    let _ = web_log_path;
    if frontend == crate::Frontend::Web {
        bail!("This build was compiled without the web frontend feature");
    }
    run_embedded(core, args).await.map(|()| None)
}

#[cfg(feature = "web")]
async fn web_shutdown() {
    let signal = tokio::select! {
        signal = termination_signal() => signal,
        Ok(()) = tokio::signal::ctrl_c() => "Ctrl+C",
    };
    eprintln!("{}", t!("cli.repl.signal_exit", signal = signal));
}
/// 等 SIGTERM / SIGHUP 到来，返回信号名（清理由调用方负责）。
#[cfg(unix)]
fn termination_signal() -> impl std::future::Future<Output = &'static str> {
    use tokio::signal::unix::{SignalKind, signal};
    let terminate = signal(SignalKind::terminate());
    let hangup = signal(SignalKind::hangup());
    async move {
        match (terminate, hangup) {
            (Ok(mut terminate), Ok(mut hangup)) => tokio::select! {
                _ = terminate.recv() => "SIGTERM",
                _ = hangup.recv() => "SIGHUP",
            },
            // 注册失败（极罕见）：退回永不就绪，不改变正常退出路径
            _ => std::future::pending().await,
        }
    }
}

/// Windows 没有这两个信号：永不就绪，退出仍走交互路径的 Ctrl+C。
#[cfg(not(unix))]
fn termination_signal() -> impl std::future::Future<Output = &'static str> {
    std::future::pending()
}

/// 交互模式默认进 TUI；`--repl` 强制行式，非 TTY（管道 / CI）或未编译 `tui` 特性时自动降级。
pub(crate) fn use_tui(args: &CliArgs) -> bool {
    #[cfg(not(feature = "tui"))]
    {
        let _ = args;
        false
    }
    #[cfg(feature = "tui")]
    {
        if args.print || args.list || args.repl {
            return false;
        }
        std::io::stdout().is_terminal() && std::io::stdin().is_terminal()
    }
}

/// 把 CLI 参数翻译成 TUI 启动选项。
#[cfg(feature = "tui")]
fn tui_options(args: &CliArgs) -> moc_tui::TuiOptions {
    let resume = if let Some(id) = &args.resume {
        Some(if id.is_empty() {
            None
        } else {
            Some(id.clone())
        })
    } else if args.continue_session {
        Some(None)
    } else {
        None
    };
    moc_tui::TuiOptions {
        cwd: args
            .cwd
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
        model: args.model.clone(),
        engine: args.engine.into(),
        plan: args.plan,
        resume,
        initial_prompt: args.prompt.clone(),
        detail: args.detail.map(Into::into),
        worktree: args.worktree_spec(),
        updates: None,
    }
}

fn make_core_config(args: &CliArgs) -> anyhow::Result<CoreConfig> {
    let cwd = match &args.cwd {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => std::env::current_dir()?.join(path),
        None => std::env::current_dir()?,
    };
    let cwd = cwd
        .canonicalize()
        .with_context(|| t!("cli.repl.no_cwd", path = cwd.display().to_string()).into_owned())?;
    let worker = std::env::current_exe().context(t!("cli.repl.no_exe").into_owned())?;
    Ok(CoreConfig {
        cwd: cwd.clone(),
        overlays: args
            .config_files
            .iter()
            .map(|path| absolute_path(path, &cwd))
            .collect(),
        session_dir: args
            .session_dir
            .as_ref()
            .map(|path| absolute_path(path, &cwd)),
        ptc_worker: Some(PtcWorkerCommand::builtin(worker)),
        ..CoreConfig::default()
    })
}

fn absolute_path(path: &Path, base: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        base.join(path)
    }
}

async fn run_embedded(core: Arc<Core>, args: CliArgs) -> anyhow::Result<()> {
    let input = input_reader();
    let mut initial_prompt = args.prompt.clone();
    if args.print && initial_prompt.is_none() {
        let mut prompt = String::new();
        loop {
            tokio::select! {
                signal = tokio::signal::ctrl_c() => { signal?; return Ok(()); }
                line = read_line(&input) => match line? {
                    Some(line) => { prompt.push_str(&line); prompt.push('\n'); }
                    None => break,
                }
            }
        }
        if prompt.is_empty() {
            bail!("{}", t!("cli.repl.no_prompt"));
        }
        initial_prompt = Some(prompt);
    }

    let server = core.server(ServerOptions::default());
    let (frontend_side, connection) = server.connect(64 * 1024);
    let renderer = Renderer::new(args.print, args.hide_thinking, args.output_format);
    let update_renderer = renderer.clone();
    let permission_input = Arc::clone(&input);
    let ask_input = Arc::clone(&input);
    let allow_tools = args.allow_tools.clone();
    let allow_dangerous = args.allow_dangerous;
    let print_mode = args.print;
    // 通知回调在 client 建立前注册；槽位在握手完成后填充。
    let notification_client = Arc::new(std::sync::Mutex::new(Option::<ClientHandle>::None));
    let update_client = Arc::clone(&notification_client);
    let active_interactions = Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
        String,
        tokio::sync::oneshot::Sender<()>,
    >::new()));
    let update_interactions = Arc::clone(&active_interactions);
    // 交互 REPL 下对首次出现的 MCP 配置错误或连接失败做一次去重提示；print 模式静默，不污染输出流。
    let mcp_reported = Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
        String,
        String,
    >::new()));
    let builder = ClientBuilder::new(ClientInfo {
        name: "moc-cli".into(),
        version: crate::VERSION.into(),
        frontend: if args.print { "print" } else { "tui" }.into(),
    })
    .request_startup_tip(
        !args.print
            && !args.list
            && std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal()
            && std::io::stderr().is_terminal(),
    )
    .capabilities(ClientCapabilities {
        // print 默认弹不出权限询问；给了 --allow-tools 或 --allow-dangerous 就换成非交互自动应答。
        permission_requests: !args.print || !args.allow_tools.is_empty() || args.allow_dangerous,
        ask_requests: !args.print,
    })
    .on_notification::<SessionUpdateMethod, _, _>(move |params, _ctx| {
        match &params.update {
            SessionUpdate::InteractionRequested { interaction } => {
                if let Some(client) = update_client.lock().expect("notify client slot").clone() {
                    let interaction = (**interaction).clone();
                    let interaction_id = interaction.interaction_id.clone();
                    let session_id = interaction.session_id.clone();
                    let operation_id = interaction.operation_id.clone();
                    match interaction.payload {
                        InteractionPayload::Permission { params } => {
                            let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
                            update_interactions
                                .lock()
                                .expect("活跃交互表")
                                .insert(interaction_id.clone(), cancel_tx);
                            let interactions = Arc::clone(&update_interactions);
                            let input = Arc::clone(&permission_input);
                            let allow = allow_tools.clone();
                            moc_shared::task::spawn(async move {
                                let resolution = if print_mode {
                                    Some(InteractionResolution::Answered {
                                        answer: InteractionAnswer::Permission {
                                            result: crate::print::auto_permission(
                                                &params,
                                                &allow,
                                                allow_dangerous,
                                            ),
                                        },
                                    })
                                } else {
                                    tokio::select! {
                                        biased;
                                        _ = &mut cancel_rx => None,
                                        _ = tokio::signal::ctrl_c() => Some(InteractionResolution::Cancelled),
                                        result = permission_prompt(input, params) => Some(match result {
                                            Ok(result) => InteractionResolution::Answered {
                                                answer: InteractionAnswer::Permission { result },
                                            },
                                            Err(_) => InteractionResolution::Cancelled,
                                        }),
                                    }
                                };
                                interactions
                                    .lock()
                                    .expect("活跃交互表")
                                    .remove(&interaction_id);
                                if let Some(resolution) = resolution {
                                    let _ = client
                                        .call::<SessionInteractionReply>(
                                            SessionInteractionReplyParams {
                                                session_id,
                                                operation_id: Some(operation_id),
                                                interaction_id,
                                                resolution,
                                            },
                                        )
                                        .await;
                                }
                            });
                        }
                        InteractionPayload::Ask { params } => {
                            let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
                            update_interactions
                                .lock()
                                .expect("活跃交互表")
                                .insert(interaction_id.clone(), cancel_tx);
                            let interactions = Arc::clone(&update_interactions);
                            let input = Arc::clone(&ask_input);
                            moc_shared::task::spawn(async move {
                                let resolution = if print_mode {
                                    Some(InteractionResolution::Unavailable {
                                        reason: Some(
                                            "print mode does not support interactive ask".into(),
                                        ),
                                    })
                                } else {
                                    tokio::select! {
                                        biased;
                                        _ = &mut cancel_rx => None,
                                        _ = tokio::signal::ctrl_c() => Some(InteractionResolution::Cancelled),
                                        result = ask_prompt(input, params) => Some(match result {
                                            Ok(result) if result.answers.is_empty() => {
                                                InteractionResolution::Dismissed
                                            }
                                            Ok(result) => InteractionResolution::Answered {
                                                answer: InteractionAnswer::Ask { result },
                                            },
                                            Err(_) => InteractionResolution::Cancelled,
                                        }),
                                    }
                                };
                                interactions
                                    .lock()
                                    .expect("活跃交互表")
                                    .remove(&interaction_id);
                                if let Some(resolution) = resolution {
                                    let _ = client
                                        .call::<SessionInteractionReply>(
                                            SessionInteractionReplyParams {
                                                session_id,
                                                operation_id: Some(operation_id),
                                                interaction_id,
                                                resolution,
                                            },
                                        )
                                        .await;
                                }
                            });
                        }
                    }
                }
            }
            SessionUpdate::InteractionResolved { interaction_id, .. } => {
                if let Some(cancel_tx) = update_interactions
                    .lock()
                    .expect("活跃交互表")
                    .remove(interaction_id)
                {
                    let _ = cancel_tx.send(());
                }
            }
            _ => {}
        }
        update_renderer.handle(params);
        std::future::ready(())
    })
    .on_notification::<McpStatusUpdated, _, _>(move |snapshot, _ctx| {
        if !print_mode {
            let mut reported = mcp_reported.lock().expect("mcp reported map");
            if let Some(err) = &snapshot.config_error {
                let key = format!("config:{}", snapshot.cwd);
                if reported.get(&key) != Some(err) {
                    reported.insert(key, err.clone());
                    eprintln!("{}", t!("cli.repl.mcp_config_error", err = err.as_str()));
                }
            }
            for server in &snapshot.servers {
                if server.phase == McpServerPhase::Failed {
                    let err = server.error.clone().unwrap_or_default();
                    let key = format!("server:{}:{}", snapshot.cwd, server.name);
                    if reported.get(&key) != Some(&err) {
                        reported.insert(key, err.clone());
                        eprintln!(
                            "{}",
                            t!(
                                "cli.repl.mcp_server_failed",
                                name = server.name.as_str(),
                                err = err.as_str()
                            )
                        );
                    }
                }
            }
        }
        std::future::ready(())
    });

    let (client, handshake) = match builder.connect(frontend_side).await {
        Ok(connection) => connection,
        Err(error) => {
            server.shutdown();
            connection.wait().await;
            return Err(error.into());
        }
    };
    if handshake.server.name != "moc-core" {
        bail!(
            "{}: {}",
            t!("cli.repl.not_moc_service"),
            handshake.server.name
        );
    }
    *notification_client.lock().expect("notify client slot") = Some(client.clone());
    let result = run_repl(&client, &input, &args, initial_prompt, &renderer).await;
    client.close().await;
    server.shutdown();
    connection.wait().await;
    result
}

async fn run_repl(
    client: &ClientHandle,
    input: &Input,
    args: &CliArgs,
    initial_prompt: Option<String>,
    renderer: &Renderer,
) -> anyhow::Result<()> {
    if args.list {
        let result = client.call::<SessionList>(SessionListParams {}).await?;
        print_sessions(&result.sessions);
        return Ok(());
    }

    let cwd = make_core_config(args)?.cwd;
    let mut session = if let Some(id) = args.resume.as_ref().filter(|id| !id.is_empty()) {
        client
            .call::<SessionLoad>(SessionLoadParams {
                omit_auxiliary: false,
                session_id: id.clone(),
                max_entries: None,
                read_only: false,
            })
            .await?
            .session
    } else if args.resume.is_some() || args.continue_session {
        let sessions = client
            .call::<SessionList>(SessionListParams {})
            .await?
            .sessions;
        let cwd_str = cwd.to_string_lossy();
        sessions
            .into_iter()
            .filter(|session| {
                session.cwd == cwd_str.as_ref()
                    || session
                        .worktree
                        .as_ref()
                        .is_some_and(|wt| wt.repo_root == cwd_str.as_ref())
            })
            .max_by_key(|session| session.updated_at_ms)
            .ok_or_else(|| anyhow::anyhow!("{}", t!("cli.repl.no_resumable")))?
    } else {
        let options = client
            .call::<moc_protocol::SessionPermissionOptions>(
                moc_protocol::SessionPermissionOptionsParams {
                    cwd: Some(cwd.to_string_lossy().into_owned()),
                    session_id: None,
                },
            )
            .await?;
        let created = client
            .call::<SessionNew>(SessionNewParams {
                permission: Some(options.opening_mode()),
                policy_version: Some(options.version),
                cwd: Some(cwd.to_string_lossy().into_owned()),
                model: args.model.clone(),
                title: None,
                engine: args.engine.into(),
                plan_active: args.plan,
                grill: moc_protocol::GrillIntensity::Off,
                fast_mode: false,
                worktree: args.worktree_spec(),
            })
            .await?;
        if let Some(wt) = &created.worktree
            && wt.status == moc_protocol::methods::SessionWorktreeStatus::PrepareFailed
        {
            eprintln!(
                "{}",
                t!(
                    "cli.cmd.worktree_prepare_failed_hint",
                    err = wt.prepare_error.as_deref().unwrap_or("")
                )
            );
        }
        created
    };
    // 订阅当前会话实时事件流（含 `--print` 模式，确保 `stream-json` 与权限/提问交互可达）。
    let mut attached_subscription = Some((
        session.id.clone(),
        attach_repl_session(client, &session.id).await?,
    ));
    // 路径归一按会话工作目录而非 CLI cwd：`--resume` 恢复的会话可能在别的目录。
    renderer.bind_session(std::path::PathBuf::from(&session.cwd));
    if let Some(selector) = &args.model
        && selector != &session.model
    {
        let result = client
            .call::<SessionSetModel>(SessionSetModelParams {
                session_id: session.id.clone(),
                selector: selector.clone(),
                overflow: SessionModelOverflowAction::Switch,
            })
            .await?;
        session = result.session;
        if let Some(overflow) = &result.overflow {
            eprintln!(
                "{}",
                t!(
                    "cli.repl.ctx_warn",
                    msg = capacity_notice(overflow, selector)
                )
            );
        }
    }
    if let Some(prompt) = initial_prompt {
        let started = std::time::Instant::now();
        match send_prompt(client, &session.id, prompt, None, args.max_turns).await {
            result if args.print => {
                return finish_print(args, renderer, &session, started, result);
            }
            Err(error) => eprintln!("{}: {error:#}", t!("cli.repl.request_failed")),
            Ok(_) => {}
        }
    }
    if args.print {
        return Ok(());
    }

    let options = client
        .call::<moc_protocol::SessionPermissionOptions>(
            moc_protocol::SessionPermissionOptionsParams {
                session_id: Some(session.id.clone()),
                cwd: None,
            },
        )
        .await;
    let permission = match options {
        Ok(options) if options.available(session.permission) => {
            session.permission.as_str().to_owned()
        }
        Ok(options) => options
            .modes
            .into_iter()
            .find(|item| item.mode == session.permission)
            .and_then(|item| item.reason)
            .map(|reason| format!("{}: {reason}", session.permission.as_str()))
            .unwrap_or_else(|| t!("core.err.permission_unavailable").into_owned()),
        Err(error) => format!("{}: {error}", t!("core.err.permission_unavailable")),
    };
    println!(
        "{}",
        t!(
            "cli.repl.banner",
            id = session.id,
            model = moc_shared::model::conversation_label(&session.model),
            state = state_label(&session),
            cwd = session.cwd,
            permission = permission
        )
    );
    if let Some(tip) = &client.server().startup_tip {
        let target = match tip.action {
            moc_protocol::StartupTipAction::InstallGitBash => "https://gitforwindows.org/",
            moc_protocol::StartupTipAction::OpenShellSettings => "tools.bash.shell",
        };
        eprintln!("{}  {target}", tip.message);
    }
    // 特性快照与 TUI 同一来源：config/get 返回的 FeatureStates；拉取失败按默认处理。
    let registry = crate::commands::registry();
    let (features, models) = client
        .call::<ConfigGet>(ConfigGetParams {})
        .await
        .map(|config| (config.features, config.models))
        .unwrap_or_else(|_| (FeatureStates::defaults(), Vec::new()));
    loop {
        print!("\n> ");
        std::io::stdout().flush()?;
        let line = tokio::select! {
            signal = tokio::signal::ctrl_c() => { signal?; break; }
            line = read_line(input) => line?,
        };
        let Some(line) = line else {
            break;
        };
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(command) = moc_protocol::BashCommand::parse(line) {
            if let Err(error) = send_bash(client, &session.id, command).await {
                eprintln!("{}: {error:#}", t!("cli.repl.command_failed"));
            }
            continue;
        }
        // `.` 独占整行时是 `/retry` 的快捷写法。
        if line.trim() == "." {
            if let Err(error) = send_retry(client, &session.id).await {
                eprintln!("{}: {error:#}", t!("cli.repl.request_failed"));
            }
            continue;
        }
        if let Some(command) = line.strip_prefix('/') {
            let prev_id = session.id.clone();
            match run_command(
                client,
                &registry,
                &features,
                &models,
                command,
                &mut session,
                input,
            )
            .await
            {
                Ok(CommandResult::Continue) => {
                    if session.id != prev_id {
                        if let Some((old_sid, old_sub)) = attached_subscription.take() {
                            let _ = client
                                .call::<SessionDetach>(SessionDetachParams {
                                    session_id: old_sid,
                                    subscription_id: old_sub,
                                })
                                .await;
                        }
                        if let Ok(sub_id) = attach_repl_session(client, &session.id).await {
                            attached_subscription = Some((session.id.clone(), sub_id));
                        }
                        renderer.bind_session(std::path::PathBuf::from(&session.cwd));
                    }
                    continue;
                }
                Ok(CommandResult::Quit) => break,
                Err(error) => eprintln!("{}: {error:#}", t!("cli.repl.command_failed")),
            }
        } else {
            if let Err(error) = send_prompt(client, &session.id, line.to_owned(), None, None).await
            {
                eprintln!("{}: {error:#}", t!("cli.repl.request_failed"));
            }
        }
    }
    Ok(())
}

/// `--print` 的收尾：按 `--output-format` 落最终输出，并把失败类别折成退出码。
///
/// text 保持旧行为（正文上 stdout、错误冒泡成退出码 1）；json / stream-json
/// 输出 [`crate::print::PrintResult`] 汇总对象；退出码 2/3 经 [`crate::CliExit`] 传出。
fn finish_print(
    args: &CliArgs,
    renderer: &Renderer,
    session: &SessionInfo,
    started: std::time::Instant,
    result: anyhow::Result<moc_protocol::methods::PromptResult>,
) -> anyhow::Result<()> {
    let report = renderer.report();
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (code, error) = crate::print::classify(args.max_turns, &report, &result);
    if args.output_format == crate::args::OutputFormat::Text {
        if let Ok(result) = &result {
            println!("{}", result.message.text());
        }
        return match code {
            0 => Ok(()),
            // 一般错误维持旧路径：原文经 anyhow 冒泡，退出码 1。
            1 => match result {
                Err(error) => Err(error),
                Ok(_) => bail!("{}", error.unwrap_or_default()),
            },
            _ => Err(crate::CliExit {
                code,
                message: error.unwrap_or_default(),
            }
            .into()),
        };
    }
    let mut out = crate::print::build_result(&session.id, &report, duration_ms, &result);
    if out.error.is_none() {
        out.error = error;
    }
    out.emit(args.output_format);
    if code == 0 {
        return Ok(());
    }
    Err(crate::CliExit {
        code,
        message: out.error.unwrap_or_default(),
    }
    .into())
}

mod commands;
use commands::run_command;
mod interaction;
use interaction::ask_prompt;
use interaction::permission_prompt;
use interaction::read_line;
use interaction::send_bash;
use interaction::send_prompt;
use interaction::send_retry;
mod display;
use display::capacity_notice;
use display::print_sessions;
use display::state_label;

fn rpc_io_error(error: std::io::Error) -> RpcError {
    RpcError::new(RpcErrorCode::InternalError.code(), error.to_string())
}

pub(super) async fn attach_repl_session(
    client: &ClientHandle,
    session_id: &str,
) -> anyhow::Result<String> {
    let attached = client
        .call::<SessionAttach>(SessionAttachParams {
            session_id: session_id.to_owned(),
            mode: SessionAttachMode::Control,
            fallback_observe: false,
            include_history: false,
            max_entries: None,
            max_message_bytes: None,
            full_messages: false,
            chat_preview: false,
            redo_page: None,
            plan_page: None,
            include_side_data: false,
        })
        .await?;
    if let moc_protocol::SessionAttachSnapshotPayload::Inline { snapshot } = attached.snapshot
        && let Some(summary) = snapshot.recoverable
    {
        let mut parts: Vec<String> = Vec::new();
        if summary.prompt_suspended {
            parts.push(t!("cli.repl.recoverable_turn").into_owned());
        }
        if summary.suspended_agents > 0 {
            parts
                .push(t!("cli.repl.recoverable_agents", n = summary.suspended_agents).into_owned());
        }
        if summary.active_goal {
            parts.push(t!("cli.repl.recoverable_goal").into_owned());
        }
        if summary.swarm_paused {
            parts.push(t!("cli.repl.recoverable_swarm").into_owned());
        }
        if !parts.is_empty() {
            eprintln!(
                "{}",
                t!("cli.repl.recoverable_hint", items = parts.join(" · "))
            );
        }
    }
    Ok(attached.subscription_id)
}

enum CommandResult {
    Continue,
    Quit,
}
