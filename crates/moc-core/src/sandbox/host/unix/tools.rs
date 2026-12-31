//! 这里只列程序自己管理的数据；不从仓库中的脚本、配置或 PATH 推导授权。
use super::super::cache::{CACHE_LEAVES, FIXED_LEAVES, HOME_LEAVES};
use super::{Host, HostPaths, Source, runtime, uid};
use std::path::{Path, PathBuf};

impl Host {
    fn path(&self, keys: &[&str], fallback: PathBuf) -> PathBuf {
        keys.iter()
            .find_map(|k| self.paths.get(k))
            .cloned()
            .unwrap_or(fallback)
    }

    fn data(&self, out: &mut HostPaths, path: &Path, source: Source) -> bool {
        let Some(real) = crate::sandbox::resolve_access_path(path) else {
            return false;
        };
        // 不把已有链接的可变落点或工具自定义前缀当成缓存目录。
        if !self.safe(&real)
            || ["/tmp", "/private/tmp"]
                .iter()
                .any(|p| real == Path::new(p))
            || (path != real && !cfg!(target_os = "macos"))
        {
            return false;
        }
        out.add(&real, source)
    }

    pub(super) fn development(&self, home: &Path, out: &mut HostPaths) {
        let cache = self.path(
            &["XDG_CACHE_HOME"],
            home.join(if cfg!(target_os = "macos") {
                "Library/Caches"
            } else {
                ".cache"
            }),
        );
        let cargo = self.path(&["CARGO_HOME"], home.join(".cargo"));
        let rustup = self.path(&["RUSTUP_HOME"], home.join(".rustup"));
        let bun = self.path(&["BUN_INSTALL"], home.join(".bun"));
        let data = self.path(&["XDG_DATA_HOME"], home.join(".local/share"));
        let pnpm = self.path(
            &["PNPM_HOME"],
            if cfg!(target_os = "macos") {
                home.join("Library/pnpm")
            } else {
                data.join("pnpm")
            },
        );
        let node = self
            .paths
            .get("NVM_BIN")
            .filter(|p| p.starts_with(home.join(".nvm/versions/node")) && p.ends_with("bin"));
        let dirs = [
            home.join(".local/bin"),
            cargo.join("bin"),
            bun.join("bin"),
            pnpm.clone(),
            self.path(&["VOLTA_HOME"], home.join(".volta")).join("bin"),
        ];
        let installed = |name: &str| {
            ["/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"]
                .iter()
                .any(|p| Path::new(p).join(name).is_file())
                || dirs
                    .iter()
                    .chain(node.into_iter())
                    .any(|bin| bin.join(name).is_file())
        };
        for dir in dirs.iter().chain(node) {
            for name in [
                "rustup",
                "cargo",
                "rustc",
                "rustfmt",
                "clippy-driver",
                "cargo-clippy",
                "cargo-fmt",
                "node",
                "npm",
                "npx",
                "pnpm",
                "pnpx",
                "corepack",
                "yarn",
                "bun",
                "bunx",
                "uv",
                "uvx",
                "pip",
                "pip3",
                "go",
                "mvn",
                "gradle",
            ] {
                let path = dir.join(name);
                if !path.is_file() || !self.safe_entry(&path, home, &cargo) {
                    continue;
                }
                let Ok(real) = path.canonicalize() else {
                    continue;
                };
                if path == real {
                    out.add(&real, Source::Entry);
                    continue;
                }
                // rustup 代理和 npm 等常以符号链接安装。不能把任意同名链接的目标加入严格模式。
                let bin = dirs
                    .iter()
                    .chain(node)
                    .any(|dir| real.parent() == Some(dir) && self.safe_entry(&real, home, &cargo));
                let runtime = node
                    .and_then(|p| p.parent())
                    .is_some_and(|p| real.starts_with(p.join("lib/node_modules")))
                    || real.starts_with(rustup.join("toolchains"))
                    || real.starts_with("/usr/bin");
                if (bin || runtime) && out.add(&real, Source::Entry) {
                    out.aliases.insert(path, real);
                }
            }
        }
        if let Some(prefix) = node.and_then(|n| n.parent()) {
            for module in ["npm", "corepack", "pnpm", "yarn"] {
                out.add(&prefix.join("lib/node_modules").join(module), Source::Entry);
            }
        }
        self.caches(home, &cache, out);
        #[cfg(target_os = "macos")]
        if installed("swift") {
            let swift = home.join("Library/Caches/org.swift.swiftpm");
            if crate::sandbox::resolve_access_path(&swift).as_ref() == Some(&swift) {
                self.data(out, &swift, Source::Cache);
            }
        }
        if installed("cargo") {
            // 有完整缓存的 Cargo 使用宿主锁。冷启动时锁与 SQLite 日志均需父目录可写，
            // 因此单独提供可复用的数据目录，不对含凭据和 bin 的 CARGO_HOME 授写。
            let locks = [
                cargo.join(".package-cache"),
                cargo.join(".package-cache-mutate"),
            ];
            let mut group = HostPaths::default();
            let warm = locks
                .iter()
                .all(|lock| self.data(&mut group, lock, Source::CargoLock))
                && ["registry", "git"]
                    .iter()
                    .all(|p| self.data(&mut group, &cargo.join(p), Source::Cache));
            if warm {
                out.items.extend(group.items);
                out.env.insert("CARGO_HOME", cargo.into());
            } else {
                let path = cache.join("moc/cargo");
                if self.data(out, &path, Source::Cache) {
                    out.env.insert("CARGO_HOME", path.into());
                }
            }
        }
        if installed("rustup") || rustup.join("toolchains").is_dir() {
            for name in ["toolchains", "downloads", "tmp", "update-hashes"] {
                self.data(out, &rustup.join(name), Source::Toolchain);
            }
            for name in ["settings.toml", "toolchains"] {
                let path = rustup.join(name);
                if self.safe(&path) {
                    out.add(&path, Source::Entry);
                }
            }
            out.env.insert("RUSTUP_HOME", rustup.into());
        }
        if installed("pnpm") || installed("corepack") || pnpm.join("store").is_dir() {
            self.pnpm(out, &pnpm, &cache);
        }
        let go = self.path(&["GOPATH"], home.join("go"));
        let gradle = self.path(&["GRADLE_USER_HOME"], home.join(".gradle"));
        for (program, keys, default) in [
            (
                "npm",
                &["npm_config_cache", "NPM_CONFIG_CACHE"][..],
                home.join(".npm"),
            ),
            ("yarn", &["YARN_CACHE_FOLDER"], cache.join("yarn")),
            ("bun", &["BUN_INSTALL_CACHE_DIR"], bun.join("install/cache")),
            ("corepack", &["COREPACK_HOME"], cache.join("node/corepack")),
            ("pip", &["PIP_CACHE_DIR"], cache.join("pip")),
            ("uv", &["UV_CACHE_DIR"], cache.join("uv")),
            ("go", &["GOMODCACHE"], go.join("pkg/mod")),
            ("go", &["GOCACHE"], cache.join("go-build")),
            ("mvn", &["MAVEN_REPO_LOCAL"], home.join(".m2/repository")),
            ("gradle", &[], gradle.join("caches")),
            ("gradle", &[], gradle.join("wrapper")),
        ] {
            let path = self.path(keys, default);
            if (installed(program)
                || path.is_dir()
                || (program == "pip" && installed("pip3"))
                || (matches!(program, "yarn" | "npm") && installed("corepack")))
                && self.data(out, &path, Source::Cache)
            {
                for key in keys {
                    out.env.insert(key, path.as_os_str().to_owned());
                }
            }
        }
    }

    fn safe_entry(&self, path: &Path, home: &Path, cargo: &Path) -> bool {
        path.starts_with(home.join(".local/bin"))
            || path.starts_with(cargo.join("bin"))
            || self.safe(path)
    }

    fn caches(&self, home: &Path, cache: &Path, out: &mut HostPaths) {
        // 直接校验候选路径，连 macOS 上的别名也不能改变授权落点。
        let root = cache.join("moc/xdg");
        if self.safe(&root) {
            out.add(&root, Source::BuildCache);
        }
        for (base, leaves) in [(cache, CACHE_LEAVES), (home, HOME_LEAVES)] {
            for &(key, leaf) in leaves {
                let path = base.join(leaf);
                if path.is_dir() && self.safe(&path) && out.add(&path, Source::Cache) {
                    out.env.insert(key, path.into());
                }
            }
        }
        for leaf in FIXED_LEAVES {
            let path = home.join(leaf);
            if path.is_dir() && self.safe(&path) {
                out.add(&path, Source::Cache);
            }
        }
    }

    fn pnpm(&self, out: &mut HostPaths, pnpm: &Path, cache: &Path) {
        let store = self.path(
            &[
                "pnpm_config_store_dir",
                "PNPM_CONFIG_STORE_DIR",
                "npm_config_store_dir",
                "PNPM_STORE_DIR",
            ],
            pnpm.join("store"),
        );
        // pnpm 12 在 Unix 上不会用 TMPDIR 选锁根。即使 /tmp 私有也要单独绑定这一个叶目录。
        let runtime = self.paths.get("XDG_RUNTIME_DIR").filter(|p| runtime(p));
        let root = runtime.map(PathBuf::as_path).unwrap_or(Path::new("/tmp"));
        let Ok(real) = root.canonicalize() else {
            return;
        };
        let lock = real.join(format!("pnpm-store-operation-locks-{}", uid()));
        let mut group = HostPaths::default();
        if !self.safe(&lock)
            || !group.add(&lock, Source::PnpmLock)
            || !self.data(&mut group, &store, Source::PnpmStore)
        {
            return;
        }
        out.items.extend(group.items);
        out.runtime = runtime.map(|_| real);
        let cache = self.path(
            &["PNPM_CONFIG_CACHE_DIR", "pnpm_config_cache_dir"],
            cache.join("pnpm"),
        );
        if self.data(out, &cache, Source::PnpmData) {
            out.env.insert("PNPM_CONFIG_CACHE_DIR", cache.into());
        }
        self.data(out, &pnpm.join("package-manager-store"), Source::PnpmData);
        out.env.insert("PNPM_CONFIG_STORE_DIR", store.into());
    }
}
