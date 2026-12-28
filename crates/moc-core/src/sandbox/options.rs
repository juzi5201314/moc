//! 选项和实际执行共用的能力判定。不能用另一个后端满足选中的模式。
use super::SandboxSupport;
use crate::config::ResolvedSandboxConfig;
use moc_i18n::t;
use moc_protocol::{SandboxModeOption as PermissionOption, SessionPermission as Mode};
use std::path::Path;

pub(crate) fn option(
    support: &SandboxSupport,
    mode: Mode,
    cwd: &Path,
    config: &ResolvedSandboxConfig,
    limits: bool,
) -> PermissionOption {
    let result = protections(support, mode, cwd, config, limits);
    let (protections, reason) = match result {
        Ok(items) => (items.into_iter().map(str::to_owned).collect(), None),
        Err(reason) => (Vec::new(), Some(reason)),
    };
    PermissionOption {
        mode,
        available: reason.is_none(),
        protections,
        reason,
    }
}

fn protections(
    support: &SandboxSupport,
    mode: Mode,
    cwd: &Path,
    config: &ResolvedSandboxConfig,
    limits: bool,
) -> Result<Vec<&'static str>, String> {
    if mode.is_unsandboxed() {
        return Ok(if mode == Mode::Yolo {
            vec![]
        } else {
            vec!["bash_guard"]
        });
    }
    if !support.supports(mode) {
        return Err(support
            .failure(mode.as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| t!("core.err.sandbox_missing").into_owned()));
    }
    #[cfg(target_os = "linux")]
    if limits && let Some(error) = support.failure(super::linux::limits_key(mode)) {
        return Err(error.to_owned());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = limits;
    let mut features = Vec::new();
    if mode == Mode::Landlock {
        if support.landlock_abi < 3 {
            return Err("Landlock ABI < 3".into());
        }
        for (conflict, field) in [
            (!config.network, "sandbox.network=false"),
            (
                !config.deny_read_paths.is_empty(),
                "sandbox.deny_read_paths",
            ),
            (
                !config.deny_write_paths.is_empty(),
                "sandbox.deny_write_paths",
            ),
        ] {
            if conflict {
                return Err(t!("core.err.sandbox_conflict", field = field).into_owned());
            }
        }
        features.push("bash_guard");
    } else {
        if !config.network {
            if !support.offline_modes.contains(&mode) {
                return Err(
                    t!("core.err.sandbox_conflict", field = "sandbox.network=false").into_owned(),
                );
            }
            features.push("network_isolation");
        }
        if let Some(runner) = support.workspace_runner {
            features.push(runner.name());
        }
        if mode == Mode::WorkspaceOnly {
            features.push("restricted_reads");
        }
        let overlay = mode == Mode::Workspace && config.overlay_home && support.home_overlay;
        if overlay {
            features.push("home_overlay");
        }
        #[cfg(target_os = "linux")]
        super::linux::validate_mounts(mode, cwd, config, overlay)?;
        #[cfg(not(target_os = "linux"))]
        let _ = cwd;
    }
    let profile = support.profile(mode, config.network);
    if profile.writes {
        features.push("landlock_write");
    }
    if profile.signals {
        features.push("signals");
    }
    if profile.abstract_socket {
        features.push("abstract_socket");
    }
    if profile.pathname_socket {
        features.push("pathname_socket");
    }
    if config.host.tmp.is_some() {
        features.push("shared_tmp");
    }
    if config.host.tools {
        features.push(if mode == Mode::WorkspaceOnly {
            "tool_entries"
        } else {
            "shared_tools"
        });
    }
    Ok(features)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_capabilities_do_not_substitute_for_each_other() {
        let mut support = SandboxSupport::full_only();
        let mut cfg = crate::sandbox::tests::config();
        let check = |s: &SandboxSupport, m, c: &ResolvedSandboxConfig| {
            option(s, m, Path::new("/work"), c, false)
        };
        assert!(!check(&support, Mode::Landlock, &cfg).available);
        support.modes.push(Mode::Landlock);
        for abi in [2, 3, 7, 9, 10] {
            support.landlock_abi = abi;
            assert_eq!(check(&support, Mode::Landlock, &cfg).available, abi >= 3);
            assert!(!check(&support, Mode::Workspace, &cfg).available);
        }
        support.modes.push(Mode::WorkspaceOnly);
        assert!(!check(&support, Mode::Workspace, &cfg).available);
        for abi in [3, 7, 9, 10] {
            support.landlock_abi = abi;
            support.profiles.clear();
            support.record(Mode::WorkspaceOnly, true, abi);
            let flags = check(&support, Mode::WorkspaceOnly, &cfg).protections;
            assert_eq!(flags.iter().any(|s| s == "abstract_socket"), abi >= 6);
            assert_eq!(flags.iter().any(|s| s == "pathname_socket"), abi >= 9);
        }
        cfg.network = false;
        assert!(!check(&support, Mode::Landlock, &cfg).available);
        cfg.network = true;
        cfg.deny_read_paths.push("/uncreated".into());
        assert!(!check(&support, Mode::Landlock, &cfg).available);
    }
}
