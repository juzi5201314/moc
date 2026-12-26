//! 编译期构建前端，并把产物嵌进二进制。
//!
//! 两条路径：
//! 1. **预打包复用（`MOC_WEB_PREBUILT_ASSETS`）**：CI 的独立 `build-web` 任务单次构建并
//!    打包 `web_assets.bin` + `web_assets.rs` 后，各平台通过该环境变量直接拷贝复用，
//!    无需安装 Node.js / pnpm，也无需重复执行 Brotli -11 压缩。
//! 2. **本地自动构建**：前端输入（`INPUTS`）变化时 cargo 才重跑本脚本；仅在
//!    `node_modules` 缺失或比 `package.json`/`pnpm-lock.yaml` 旧时执行 `pnpm install`，
//!    随后 `pnpm run build` 输出到 `OUT_DIR/dist`（经 `MOC_WEB_OUT_DIR` 传给 `vite.config.ts`），
//!    再由 Node.js 内置 `node:zlib`（`scripts/pack-assets.mjs`）生成 `web_assets.bin` 与 `web_assets.rs`
//!    （`release`/`dist` 档位并发执行 Brotli -11 压缩，`dev`/`test` 跳过压缩）。
//!
//! 产物不落在源码树里：被监视的路径里不会出现本脚本自己写的文件，否则每次编译都会判定过期。
//! sourcemap（`*.map`）不进二进制：它是给开发时的 `pnpm dev` 用的，生产前端靠 `vite.config.ts` 关掉生成。

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

/// 影响前端产物的输入，相对 `web/`。只列源码与配置：`node_modules`、`dist` 不在内。
const INPUTS: &[&str] = &[
    "src",
    "public",
    "scripts",
    "index.html",
    "package.json",
    "pnpm-lock.yaml",
    "vite.config.ts",
    "tsconfig.json",
    "tsconfig.app.json",
    "tsconfig.node.json",
];

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("cargo 总会设置 OUT_DIR"));
    println!("cargo:rerun-if-env-changed=MOC_WEB_PREBUILT_ASSETS");

    if let Some(prebuilt) = env::var_os("MOC_WEB_PREBUILT_ASSETS").filter(|v| !v.is_empty()) {
        let prebuilt_dir = PathBuf::from(prebuilt);
        let bin_src = prebuilt_dir.join("web_assets.bin");
        let rs_src = prebuilt_dir.join("web_assets.rs");
        println!("cargo:rerun-if-changed={}", bin_src.display());
        println!("cargo:rerun-if-changed={}", rs_src.display());
        fs::copy(&bin_src, out_dir.join("web_assets.bin")).unwrap_or_else(|error| {
            panic!("复制预打包资源 {} 失败：{error}", bin_src.display());
        });
        fs::copy(&rs_src, out_dir.join("web_assets.rs")).unwrap_or_else(|error| {
            panic!("复制预打包索引 {} 失败：{error}", rs_src.display());
        });
        return;
    }

    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("cargo 总会设置 CARGO_MANIFEST_DIR"),
    );
    let web = manifest_dir.join("web");
    for input in INPUTS {
        println!("cargo:rerun-if-changed=web/{input}");
    }

    let dist = out_dir.join("dist");
    let pnpm = pnpm(&web);
    if !node_modules_fresh(&web) {
        run(&pnpm, &web, &dist, &["install", "--frozen-lockfile"]);
    }
    run(&pnpm, &web, &dist, &["run", "build"]);

    let compress = matches!(env::var("PROFILE").as_deref(), Ok("release" | "dist"));
    pack_assets(&web, &dist, &out_dir, compress);
}

fn pack_assets(web: &Path, dist: &Path, out_dir: &Path, compress: bool) {
    let node = find_program("node").unwrap_or_else(|| panic!("打包 Web 资源需要 Node.js（>= 22）"));
    let script = web.join("scripts").join("pack-assets.mjs");
    let mut cmd = Command::new(&node);
    cmd.arg(&script)
        .arg("--dist")
        .arg(dist)
        .arg("--out")
        .arg(out_dir)
        .arg(if compress {
            "--compress"
        } else {
            "--no-compress"
        })
        .current_dir(web)
        // cargo 把构建脚本的 stdout 当作 `cargo:` 指令解析，子进程输出一律转到 stderr。
        .stdout(io::stderr());
    if env::var_os("UV_THREADPOOL_SIZE").is_none()
        && let Ok(threads) = std::thread::available_parallelism()
    {
        cmd.env("UV_THREADPOOL_SIZE", usize::from(threads).min(32).to_string());
    }
    let status = cmd
        .status()
        .unwrap_or_else(|error| panic!("启动 {node} 失败：{error}"));
    assert!(
        status.success(),
        "`node scripts/pack-assets.mjs` 失败：{status}"
    );
}

/// 当 `node_modules/.modules.yaml` 与 `vite` 可执行入口存在且不早于锁文件时，跳过重复 `pnpm install`。
fn node_modules_fresh(web: &Path) -> bool {
    let modules_yaml = web.join("node_modules").join(".modules.yaml");
    let Some(installed_at) = file_mtime(&modules_yaml) else {
        return false;
    };
    let vite_bin = web.join("node_modules").join(".bin");
    if !vite_bin.join("vite").exists() && !vite_bin.join("vite.cmd").exists() {
        return false;
    }
    for manifest in ["package.json", "pnpm-lock.yaml"] {
        let Some(manifest_at) = file_mtime(&web.join(manifest)) else {
            return false;
        };
        if installed_at < manifest_at {
            return false;
        }
    }
    true
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// 调用 pnpm 的方式：可执行文件与前置参数。
struct Pnpm {
    program: String,
    prefix: Vec<String>,
}

/// PATH 上有 pnpm 直接用；否则借 npm 运行 `packageManager` 钉住的 pnpm。
fn pnpm(web: &Path) -> Pnpm {
    if let Some(program) = find_program("pnpm") {
        return Pnpm {
            program,
            prefix: Vec::new(),
        };
    }
    let program = find_program("npm")
        .unwrap_or_else(|| panic!("构建 Web 前端需要 Node.js，并在 PATH 上提供 pnpm 或 npm"));
    let prefix = vec![
        "exec".to_owned(),
        "--yes".to_owned(),
        format!("--package={}", package_manager(web)),
        "--".to_owned(),
        "pnpm".to_owned(),
    ];
    Pnpm { program, prefix }
}

/// Windows 上 pnpm/npm 多是 `.cmd` 包装，`Command` 只会自动补 `.exe`，所以两种名字都试。
fn find_program(name: &str) -> Option<String> {
    [name.to_owned(), format!("{name}.cmd")]
        .into_iter()
        .find(|program| {
            Command::new(program)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
}

/// `packageManager` 形如 `pnpm@12.15.0+sha512.…`；npm exec 不认哈希后缀，只取版本部分。
fn package_manager(web: &Path) -> String {
    let path = web.join("package.json");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("读取 {} 失败：{error}", path.display()));
    let manifest: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("解析 {} 失败：{error}", path.display()));
    let spec = manifest["packageManager"]
        .as_str()
        .filter(|spec| spec.starts_with("pnpm@"))
        .unwrap_or_else(|| panic!("{} 的 packageManager 必须钉住 pnpm 版本", path.display()));
    spec.split_once('+')
        .map_or(spec, |(version, _)| version)
        .to_owned()
}

fn run(pnpm: &Pnpm, web: &Path, dist: &Path, args: &[&str]) {
    let status = Command::new(&pnpm.program)
        .args(&pnpm.prefix)
        .args(args)
        .current_dir(web)
        .env("MOC_WEB_OUT_DIR", dist)
        // cargo 把构建脚本的 stdout 当作 `cargo:` 指令解析，子进程输出一律转到 stderr。
        .stdout(io::stderr())
        .status()
        .unwrap_or_else(|error| panic!("启动 {} 失败：{error}", pnpm.program));
    assert!(status.success(), "`pnpm {}` 失败：{status}", args.join(" "));
}
