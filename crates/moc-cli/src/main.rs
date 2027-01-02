use clap::Parser;

#[global_allocator]
static GLOBAL_ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

// 与 libmimalloc-sys 0.1.49 内嵌 mimalloc v3 `enum mi_option_e` 对齐的选项编号。
const MI_OPTION_ARENA_EAGER_COMMIT: std::ffi::c_int = 4;
const MI_OPTION_PURGE_DECOMMITS: std::ffi::c_int = 5;
const MI_OPTION_PURGE_DELAY: std::ffi::c_int = 15;
const MI_OPTION_ARENA_PURGE_MULT: std::ffi::c_int = 24;
const MI_OPTION_ALLOW_THP: std::ffi::c_int = 43;

unsafe extern "C" {
    fn mi_option_set_default(option: std::ffi::c_int, value: std::ffi::c_long);
    fn mi_collect(force: bool);
}

fn reclaim_allocator_pages() {
    // SAFETY: `mi_collect(true)` 线程安全，强制整理当前与已放弃页并立即向 OS 归还空闲段。
    unsafe {
        mi_collect(true);
    }
}

/// 为常驻本地服务收紧 mimalloc 默认策略（仅当用户未通过 `MIMALLOC_*` 显式覆盖时生效）：
/// 关闭 arena 预提交与透明大页、缩短 purge 延迟，并在 `IdleReclaim` 时主动触发页归还。
fn configure_allocator() {
    // SAFETY: 选项编号与内嵌 mimalloc v3 头文件一致；`mi_option_set_default` 不覆盖环境变量。
    unsafe {
        mi_option_set_default(MI_OPTION_ARENA_EAGER_COMMIT, 0);
        mi_option_set_default(MI_OPTION_PURGE_DECOMMITS, 1);
        mi_option_set_default(MI_OPTION_PURGE_DELAY, 10);
        mi_option_set_default(MI_OPTION_ARENA_PURGE_MULT, 1);
        mi_option_set_default(MI_OPTION_ALLOW_THP, 0);
    }
    moc_shared::memory::register_reclaim_hook(reclaim_allocator_pages);
}

/// 按本地多会话控制面负载限制 Tokio 线程池规模：默认将 worker 线程限制在 2..=4，
/// 避免高核数机器起数十条空闲线程并成倍放大 TLS 缓存（PieceMemo/ZSTD_CCtx）与分配器 arena。
/// 需要压测或特殊场景可通过 `MOC_TOKIO_WORKERS` 覆盖。
fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(2);
    let workers = std::env::var("MOC_TOKIO_WORKERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&count| count > 0)
        .unwrap_or_else(|| cores.clamp(2, 4));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(32)
        .thread_keep_alive(std::time::Duration::from_secs(5))
        .enable_all()
        .build()
}

fn main() -> anyhow::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        if let Some(status) = moc_core::sandbox::dispatch_launcher()? {
            std::process::exit(status);
        }
    }
    configure_allocator();
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--ptc-worker")
    {
        reclaim_allocator_pages();
        #[cfg(target_os = "linux")]
        moc_core::sandbox::restrict_worker()?;
        #[cfg(any(target_os = "macos", windows))]
        if std::env::args_os()
            .nth(2)
            .is_some_and(|flag| flag == "--ready")
        {
            moc_core::sandbox::worker_ready()?;
        }
        return moc_ptc_worker::run_stdio().map_err(anyhow::Error::msg);
    }
    // 尽早注入产品版本与 TLS 加密提供方：确保核心与三个前端读到一致版本，且所有 HTTPS 调用就绪。
    moc_shared::set_version(moc_cli::VERSION);
    moc_llm::ensure_tls_provider();
    // 先按系统语言初始化：配置加载前的错误（含配置本身的错误）也能本地化；
    // CLI 启动 Core 加载配置后再按 language 字段覆盖。
    moc_shared::i18n::init("auto");
    let mut argv: Vec<String> = std::env::args().collect();
    if argv.get(1).is_some_and(|arg| arg == moc_cli::shared::ENTRY) {
        let _image = moc_cli::shared::image::pin()?;
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let _ = moc_core::sandbox::register_launcher();
        return build_runtime()?.block_on(moc_cli::shared::serve());
    }
    if argv.get(1).is_some_and(|arg| arg == "update") {
        let args = moc_cli::update::UpdateArgs::parse_from(argv.into_iter().skip(1));
        return build_runtime()?.block_on(moc_cli::update::run(args));
    }
    // 其余参数保持平铺；`moc web` / `moc acp` 只剥掉位置上的子命令名。
    let frontend = match argv.get(1).map(String::as_str) {
        Some("web" | moc_cli::restart::ENTRY) => Some(moc_cli::Frontend::Web),
        Some("acp") => Some(moc_cli::Frontend::Acp),
        _ => None,
    };
    if frontend.is_some() {
        argv.remove(1);
    }
    let frontend = frontend.unwrap_or(moc_cli::Frontend::Default);
    // worker 只需要同步 stdio，CLI 路径才创建 Tokio 运行时。
    let args = moc_cli::CliArgs::parse_from(argv);
    let image = (!moc_cli::is_shared(&args, frontend))
        .then(moc_cli::shared::image::pin)
        .transpose()?;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if !moc_cli::is_shared(&args, frontend) {
        let _ = moc_core::sandbox::register_launcher();
    }
    let result = build_runtime()?.block_on(moc_cli::run(args, frontend));
    // Core 和运行时已退出。Windows 重启后父进程会常驻等待，不能继续持有映像锁。
    drop(image);
    // `--print` 的失败类别（权限拒绝 / 超出轮次）编码在 CliExit.code 里，
    // 按它退出；普通错误走 anyhow 默认的退出码 1。
    match result {
        Err(error) => {
            if let Some(exit) = error.downcast_ref::<moc_cli::CliExit>() {
                if !exit.message.is_empty() {
                    eprintln!("{}", exit.message);
                }
                std::process::exit(exit.code);
            }
            Err(error)
        }
        Ok(Some(restart)) => restart.launch(),
        Ok(None) => Ok(()),
    }
}
