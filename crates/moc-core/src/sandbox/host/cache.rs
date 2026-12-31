//! 通用缓存只共享 moc 的目录。特殊工具可复用核实过的宿主数据，否则写入通用缓存。
use super::{Access, SandboxPolicy, Source};
use std::{collections::BTreeMap, ffi::OsString, path::Path};

// Unix 下相对于宿主缓存根的独立数据目录。只复用已有目录，不预建每个工具的缓存。
pub(super) const CACHE_LEAVES: &[(&str, &str)] = &[
    ("ZIG_GLOBAL_CACHE_DIR", "zig"),
    ("CCACHE_DIR", "ccache"),
    ("SCCACHE_DIR", "sccache"),
    ("DENO_DIR", "deno"),
    ("GOLANGCI_LINT_CACHE", "golangci-lint"),
    ("GOPLSCACHE", "gopls"),
    ("COURSIER_CACHE", "coursier/v1"),
    ("COMPOSER_CACHE_DIR", "composer"),
    ("PIPENV_CACHE_DIR", "pipenv"),
    ("PDM_CACHE_DIR", "pdm"),
    ("HF_HUB_CACHE", "huggingface/hub"),
    ("HF_DATASETS_CACHE", "huggingface/datasets"),
];

// 同样只复用叶目录，不授写包含凭据、工具入口或配置的父目录。
pub(super) const HOME_LEAVES: &[(&str, &str)] = &[
    ("BUNDLE_USER_CACHE", ".bundle/cache"),
    ("GEM_SPEC_CACHE", ".gem/specs"),
    ("CUDA_CACHE_PATH", ".nv/ComputeCache"),
    ("CUPY_CACHE_DIR", ".cupy/kernel_cache"),
    #[cfg(unix)]
    ("NUGET_PACKAGES", ".nuget/packages"),
    #[cfg(unix)]
    ("NUGET_HTTP_CACHE_PATH", ".local/share/NuGet/http-cache"),
];

// 这些目录位于用户目录内，不通过 XDG 或单独的缓存变量定位。
pub(super) const FIXED_LEAVES: &[&str] = &[
    ".ivy2/cache",
    ".sbt/boot",
    ".m2/wrapper/dists",
    ".android/cache",
    ".hex/packages",
    ".opam/download-cache",
    ".cabal/packages",
    ".julia/compiled",
    ".julia/artifacts",
    ".julia/packages",
];
// 含入口、虚拟环境、浏览器或编译产物的缓存仅重定向，不新增宿主授权。
const MANAGED: &[(&str, &str)] = &[
    ("BAZELISK_HOME", "bazelisk"),
    ("HUGO_CACHEDIR", "hugo"),
    ("HOMEBREW_CACHE", "Homebrew"),
    ("PUB_CACHE", "pub"),
    ("ELM_HOME", "elm"),
    ("POETRY_CACHE_DIR", "pypoetry"),
    ("CONDA_PKGS_DIRS", "conda/pkgs"),
    ("VIRTUALENV_OVERRIDE_APP_DATA", "virtualenv"),
    ("PRE_COMMIT_HOME", "pre-commit"),
    ("PLAYWRIGHT_BROWSERS_PATH", "ms-playwright"),
    ("PUPPETEER_CACHE_DIR", "puppeteer"),
    ("CYPRESS_CACHE_FOLDER", "Cypress"),
    ("electron_config_cache", "electron"),
    ("ELECTRON_BUILDER_CACHE", "electron-builder"),
    ("NUMBA_CACHE_DIR", "numba"),
    ("TRITON_CACHE_DIR", "triton"),
    ("TORCH_HOME", "torch"),
    ("TORCH_EXTENSIONS_DIR", "torch_extensions"),
    ("TORCHINDUCTOR_CACHE_DIR", "torchinductor"),
    ("MESA_SHADER_CACHE_DIR", "mesa"),
];

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl SandboxPolicy {
    pub(super) fn build_cache(&self) -> Option<&Path> {
        let item = self
            .host
            .items
            .iter()
            .find(|i| i.source == Source::BuildCache)?;
        (item.access(self) == Some(Access::Write)
            && !self.denied(&item.path, Access::Write)
            && item.active())
        .then_some(&item.path)
    }

    pub(super) fn cache_env(
        &self,
        root: Option<&Path>,
        private: &Path,
        env: &mut BTreeMap<&'static str, OsString>,
    ) {
        let private = private.join("cache");
        // Windows 的构建根还存放 Cargo 和 NuGet，通用工具使用独立子目录。
        #[cfg(windows)]
        let xdg = root.map(|p| p.join("xdg"));
        #[cfg(windows)]
        let root = xdg.as_deref().filter(|p| !self.denied(p, Access::Write));
        let xdg = root.unwrap_or(&private);
        env.insert("XDG_CACHE_HOME", xdg.into());
        for &(key, leaf) in CACHE_LEAVES.iter().chain(HOME_LEAVES).chain(MANAGED) {
            if let Some(path) = env.get(key).map(Path::new)
                && !self.denied(path, Access::Write)
                && !(self.read_only && self.overlaps_project(path))
            {
                continue;
            }
            let path = xdg.join(leaf);
            let path = if self.denied(&path, Access::Write) {
                private.join(leaf)
            } else {
                path
            };
            env.insert(key, path.into());
        }
    }

    // 专用变量只是默认值（如 Playwright 用 0 表示本地安装），显式值不授予路径权限。
    pub(in crate::sandbox) fn cache_default(&self, key: &str) -> bool {
        self.host.tools
            && self.mode == super::Mode::Workspace
            && CACHE_LEAVES
                .iter()
                .chain(HOME_LEAVES)
                .chain(MANAGED)
                .any(|&(k, _)| k == key || (cfg!(windows) && k.eq_ignore_ascii_case(key)))
    }
}
