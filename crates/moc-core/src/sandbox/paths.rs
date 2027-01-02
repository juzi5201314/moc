//! 路径权限的公共部分。挂载别名和私有目录只在后端生成，不参与宿主文件授权。
#[cfg(not(windows))]
use super::resolved_runtime_read_roots;
use super::{Access, Decision, SandboxPolicy, is_within, resolve_access_path};
use moc_protocol::SessionPermission as Mode;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 以十进制字符串穿过 TOML 和前端，避免大 inode 在 JS 中丢失精度。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Directory {
    pub path: PathBuf,
    pub resolved: PathBuf,
    pub device: String,
    pub inode: String,
}

impl Directory {
    pub(crate) fn capture(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let resolved = path.canonicalize().ok()?;
            let meta = resolved.symlink_metadata().ok()?;
            if !path.is_absolute()
                || !meta.is_dir()
                || resolved.parent().is_none()
                || resolved.starts_with("/proc")
                || resolved.starts_with("/dev")
                || resolved.starts_with("/sys")
                || path.to_str().is_none()
                || resolved.to_str().is_none()
            {
                return None;
            }
            Some(Self {
                path: path.into(),
                resolved,
                device: meta.dev().to_string(),
                inode: meta.ino().to_string(),
            })
        }
        #[cfg(windows)]
        {
            let resolved = super::windows::landing(path).ok()?;
            let (device, inode, kind) = super::windows::identity(&resolved).ok()?;
            if !kind.is_dir() || resolved.parent().is_none() {
                return None;
            }
            Some(Self {
                path: path.into(),
                resolved,
                device: device.to_string(),
                inode: inode.to_string(),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            None
        }
    }

    pub(crate) fn active(&self) -> bool {
        Self::capture(&self.path).as_ref() == Some(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellGrant {
    pub directory: Directory,
    pub access: Access,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source {
    Temporary,
    Cache,
    BuildCache,
    Toolchain,
    Entry,
    PnpmStore,
    PnpmLock,
    PnpmData,
    CargoLock,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Root<'a> {
    pub path: &'a Path,
    pub access: Access,
}

impl SandboxPolicy {
    /// 仅复用已核实的工作树缓存或 Cargo 默认目录，命令参数和环境变量不能扩大写入范围。
    pub(crate) fn restrict_writes(&mut self, shared_target: Option<PathBuf>) {
        self.read_only = true;
        self.overlay_home = false;
        if !self.host.tools || self.mode == Mode::WorkspaceOnly {
            return;
        }
        let target = shared_target.or_else(|| {
            self.workspace
                .join("Cargo.toml")
                .is_file()
                .then(|| self.workspace.join("target"))
        });
        if let Some(path) = target
            && !is_within(&self.workspace, &path)
            && !self.denied(&path, Access::Write)
        {
            self.read_only_target = Directory::capture(&path).filter(|dir| dir.resolved == path);
        }
    }
    /// 返回宿主真实路径。仅 Shell 使用系统挂载和 Shell 目录批准；正则和文件工具临时批准不进入挂载表。
    pub(crate) fn roots(&self, shell: bool) -> Vec<Root<'_>> {
        use Access::{Read, Write};
        let mut roots = vec![Root {
            path: &self.workspace,
            access: Write,
        }];
        for (paths, access) in [
            (&self.extra_read, Read),
            (&self.extra_write, Write),
            (&self.worktree_write, Write),
        ] {
            roots.extend(paths.iter().map(|path| Root { path, access }));
        }
        roots.extend(
            self.allowed_dirs
                .iter()
                .filter_map(|rule| rule.existing_mount_path())
                .map(|path| Root {
                    path,
                    access: Write,
                }),
        );
        roots.extend(
            self.remembered
                .iter()
                .filter(|item| item.active())
                .map(|item| Root {
                    path: &item.resolved,
                    access: Read,
                }),
        );
        if shell {
            roots.extend(
                self.shell
                    .iter()
                    .filter(|g| g.directory.active())
                    .map(|g| Root {
                        path: &g.directory.resolved,
                        access: g.access,
                    }),
            );
        }
        // 项目和已有授权只提供读取。临时目录、工具缓存与构建目录独立授权，不继承目录写权限。
        if self.read_only {
            for root in &mut roots {
                root.access = Read;
            }
            if shell && let Some(target) = &self.read_only_target {
                roots.push(Root {
                    path: &target.resolved,
                    access: Write,
                });
            }
        }
        roots.extend(self.host.roots(self));
        roots.retain_mut(|root| {
            if self.turbo
                && root.path != self.workspace
                && !self.worktree_write.iter().any(|dir| root.path == dir)
            {
                root.access = Read;
            }
            if self.denied(root.path, Read) {
                return false;
            }
            if (self.read_only && !shell) || self.denied(root.path, Write) {
                root.access = Read;
            }
            true
        });
        // 弱授权不能把工作区或其他显式可写路径降为只读。父级先挂，按整段路径比较。
        roots.sort_by(|a, b| {
            a.path
                .cmp(b.path)
                .then_with(|| (a.access == Read).cmp(&(b.access == Read)))
        });
        roots.dedup_by_key(|r| r.path);
        roots
    }

    pub(crate) fn denied(&self, path: &Path, access: Access) -> bool {
        let denies = |root: &PathBuf| {
            is_within(path, root)
                && !(self.workspace != *root
                    && self.workspace.starts_with(root)
                    && !self.worktree_write.is_empty()
                    && (is_within(path, &self.workspace)
                        || self
                            .resolved_worktree_write
                            .iter()
                            .chain(
                                self.worktree_write
                                    .get(self.resolved_worktree_write.len()..)
                                    .into_iter()
                                    .flatten(),
                            )
                            .any(|p| p != root && p.starts_with(root) && is_within(path, p))))
        };
        self.resolved_deny_read
            .iter()
            .chain(
                self.deny_read
                    .get(self.resolved_deny_read.len()..)
                    .into_iter()
                    .flatten(),
            )
            .any(denies)
            || (access == Access::Write
                && self
                    .resolved_deny_write
                    .iter()
                    .chain(
                        self.deny_write
                            .get(self.resolved_deny_write.len()..)
                            .into_iter()
                            .flatten(),
                    )
                    .any(denies))
    }

    pub(crate) fn check(&self, path: &Path, access: Access) -> Decision {
        self.check_with_resolved(path, access).0
    }

    /// 判定路径访问并同时返回目标路径的规范化落点（用于单次调用授权缓存）。
    pub(crate) fn check_with_resolved(
        &self,
        path: &Path,
        access: Access,
    ) -> (Decision, Option<PathBuf>) {
        self.path_decision_with_resolved(path, access, false)
    }

    pub(crate) fn path_decision(&self, path: &Path, access: Access, shell: bool) -> Decision {
        self.path_decision_with_resolved(path, access, shell).0
    }

    fn path_decision_with_resolved(
        &self,
        path: &Path,
        access: Access,
        shell: bool,
    ) -> (Decision, Option<PathBuf>) {
        if self.read_only && access == Access::Write && !shell {
            return (Decision::Deny, None);
        }
        let turbo_write = self.turbo && access == Access::Write && !shell;
        if self.mode.is_unsandboxed() && !turbo_write {
            return (Decision::Allow, None);
        }
        let Some(path) = resolve_access_path(path) else {
            return (
                if turbo_write {
                    Decision::Deny
                } else {
                    self.outside_decision(access)
                },
                None,
            );
        };
        if turbo_write && !path.starts_with(&self.workspace) {
            return (Decision::Deny, Some(path));
        }
        if self.mode.is_unsandboxed() {
            return (Decision::Allow, Some(path));
        }
        #[cfg(windows)]
        if super::windows::landing(&path).is_err() {
            return (Decision::Deny, Some(path));
        }
        if self.denied(&path, access) {
            return (Decision::Deny, Some(path));
        }
        // 仓库内的逐文件检查不必反复遍历工具目录和复核所有宿主身份。
        if (!self.read_only || access == Access::Read) && is_within(&path, &self.workspace) {
            return (Decision::Allow, Some(path));
        }
        #[cfg(windows)]
        let host_read = self.mode != Mode::WorkspaceOnly && super::windows::fixed(&path)
            || super::windows::runtime_read(&path);
        #[cfg(not(windows))]
        let host_read = self.mode != Mode::WorkspaceOnly
            || resolved_runtime_read_roots()
                .iter()
                .any(|root| is_within(&path, root));
        if access == Access::Read && host_read {
            return (Decision::Allow, Some(path));
        }
        if !shell {
            let resolved_roots = match access {
                Access::Write => &self.resolved_write_roots,
                Access::Read => &self.resolved_read_roots,
            };
            if resolved_roots.iter().any(|root| is_within(&path, root))
                || self
                    .allowed_dirs
                    .iter()
                    .any(|rule| rule.matches_sandbox_path(&path))
            {
                return (Decision::Allow, Some(path));
            }
        }
        if self.roots(shell).iter().any(|root| {
            (access == Access::Read || root.access == Access::Write) && is_within(&path, root.path)
        }) {
            (Decision::Allow, Some(path))
        } else {
            (self.outside_decision(access), Some(path))
        }
    }
}
