//! 编译期构建前端，并把产物嵌进二进制。
//!
//! 两条路径：
//! 1. **预打包复用（`MOC_WEB_PREBUILT_ASSETS`）**：CI 的独立 `build-web` 任务单次构建并
//!    打包 `web_assets.bin` + `web_assets.rs` 后，各平台通过该环境变量直接拷贝复用，
//!    无需安装 Node.js / pnpm，也无需重复执行 Brotli -11 压缩。
//! 2. **本地自动构建**：前端输入（`INPUTS`）变化时 cargo 才重跑本脚本；仅在
//!    `node_modules` 缺失或比 `package.json`/`pnpm-lock.yaml` 旧时执行 `pnpm install`，
//!    随后 `pnpm run build` 输出到 `OUT_DIR/dist`（经 `MOC_WEB_OUT_DIR` 传给 `vite.config.ts`），
//!    跳过已高熵压缩扩展名并按 CPU 核数并发完成每文件独立 Brotli 压缩。
//!
//! 产物不落在源码树里：被监视的路径里不会出现本脚本自己写的文件，否则每次编译都会判定过期。
//! sourcemap（`*.map`）不进二进制：它是给开发时的 `pnpm dev` 用的，生产前端靠 `vite.config.ts` 关掉生成。

use std::env;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

/// 只影响构建期耗时与嵌入体积：release 用最高等级 11 换最小体积；
/// 其余 profile 前端一改就要重压，用 4 级兼顾速度与体积。
const RELEASE_QUALITY: u32 = 11;
const DEV_QUALITY: u32 = 4;
const BROTLI_LG_WINDOW: u32 = 22;
const MIN_COMPRESS_BYTES: usize = 1024;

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

/// 已高熵压缩的媒体/字体/归档格式：二次 Brotli 压缩几乎零收益却白耗 CPU。
const PRECOMPRESSED_EXTENSIONS: &[&str] = &[
    "avif", "br", "gif", "gz", "ico", "jpeg", "jpg", "mp3", "mp4", "ogg", "png", "webm", "webp",
    "woff2", "zst",
];

/// 纯文本 Web 资源扩展名：启用 Brotli UTF-8 文本模式进一步提升压缩率。
const TEXT_EXTENSIONS: &[&str] = &[
    "css", "html", "js", "json", "mjs", "svg", "txt", "webmanifest", "xml",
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

    // (URL 路径, 文件路径, 文件内容)；按 URL 排序，运行时二分查找。
    let mut assets: Vec<(String, PathBuf, Vec<u8>)> = Vec::new();
    let mut files = Vec::new();
    collect_files(&dist, &mut files);
    for file in files {
        if has_extension(&file, "map") {
            continue;
        }
        let relative = file
            .strip_prefix(&dist)
            .expect("collect_files 只返回 dist 内的路径");
        let url = format!(
            "/{}",
            relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        );
        let body =
            fs::read(&file).unwrap_or_else(|error| panic!("读取 {} 失败：{error}", file.display()));
        assets.push((url, file, body));
    }
    assets.sort_by(|a, b| a.0.cmp(&b.0));

    let quality = if env::var("PROFILE").as_deref() == Ok("release") {
        RELEASE_QUALITY
    } else {
        DEV_QUALITY
    };

    let compressed_slots = compress_parallel(&assets, quality);

    let mut packed = Vec::new();
    let mut source = String::from("static ASSETS: &[Asset] = &[\n");
    for ((url, _, body), compressed) in assets.iter().zip(compressed_slots.into_iter()) {
        let (stored, encoded) = match compressed {
            Some(ref data) if data.len() < body.len() => (data.as_slice(), true),
            _ => (body.as_slice(), false),
        };
        let offset = packed.len();
        let etag = fnv1a_64(body);
        packed.extend_from_slice(stored);
        source.push_str(&format!(
            "Asset {{ path: {url:?}, offset: {offset}, stored_len: {}, raw_len: {}, etag: {etag:#018x}, compressed: {encoded} }},\n",
            stored.len(),
            body.len(),
        ));
    }
    source.push_str("] ;\nstatic ARCHIVE: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/web_assets.bin\"));\n");
    fs::write(out_dir.join("web_assets.bin"), packed).expect("OUT_DIR 可写");
    fs::write(out_dir.join("web_assets.rs"), source).expect("OUT_DIR 可写");
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn should_compress(path: &Path, raw_len: usize) -> bool {
    if raw_len < MIN_COMPRESS_BYTES {
        return false;
    }
    !path.extension().is_some_and(|ext| {
        PRECOMPRESSED_EXTENSIONS
            .iter()
            .any(|skip| ext.eq_ignore_ascii_case(skip))
    })
}

fn is_text_asset(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        TEXT_EXTENSIONS
            .iter()
            .any(|text| ext.eq_ignore_ascii_case(text))
    })
}

fn compress_brotli(path: &Path, body: &[u8], quality: u32) -> Vec<u8> {
    let mut params = brotli::enc::BrotliEncoderParams::default();
    params.quality = quality as i32;
    params.lgwin = BROTLI_LG_WINDOW as i32;
    params.size_hint = body.len();
    if is_text_asset(path) {
        params.mode = brotli::enc::backward_references::BrotliEncoderMode::BROTLI_MODE_TEXT;
    }
    let mut out = Vec::with_capacity(body.len() / 2);
    {
        let mut writer = brotli::CompressorWriter::with_params(&mut out, 4096, &params);
        writer
            .write_all(body)
            .expect("brotli 压缩 web 资源失败");
    }
    out
}

fn compress_parallel(assets: &[(String, PathBuf, Vec<u8>)], quality: u32) -> Vec<Option<Vec<u8>>> {
    let mut results: Vec<Option<Vec<u8>>> = (0..assets.len()).map(|_| None).collect();
    let worker_count = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .min(assets.len().max(1));

    if worker_count <= 1 {
        for ((_, path, body), slot) in assets.iter().zip(results.iter_mut()) {
            if should_compress(path, body.len()) {
                *slot = Some(compress_brotli(path, body, quality));
            }
        }
        return results;
    }

    let next_index = AtomicUsize::new(0);
    let results_mutex: Vec<std::sync::Mutex<Option<Vec<u8>>>> =
        (0..assets.len()).map(|_| std::sync::Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let next_index = &next_index;
            let results_mutex = &results_mutex;
            scope.spawn(move || {
                loop {
                    let index = next_index.fetch_add(1, Ordering::Relaxed);
                    if index >= assets.len() {
                        break;
                    }
                    let (_, ref path, ref body) = assets[index];
                    if should_compress(path, body.len()) {
                        let compressed = compress_brotli(path, body, quality);
                        *results_mutex[index].lock().expect("锁未中毒") = Some(compressed);
                    }
                }
            });
        }
    });

    for (dst, src) in results.iter_mut().zip(results_mutex.into_iter()) {
        *dst = src.into_inner().expect("锁未中毒");
    }
    results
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

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|error| panic!("读取 {} 失败：{error}", dir.display()));
    for entry in entries {
        let path = entry
            .unwrap_or_else(|error| panic!("读取 {} 目录项失败：{error}", dir.display()))
            .path();
        if path.is_dir() {
            collect_files(&path, files);
        } else if path.is_file() {
            files.push(path);
        }
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
}
