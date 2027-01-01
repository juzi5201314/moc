//! 选项和实际执行共用的能力判定。不能用另一个后端满足选中的模式。
use super::{SandboxSupport, ShellNetwork};
use crate::config::ResolvedSandboxConfig;
use moc_i18n::t;
use moc_protocol::{
    SandboxModeOption as PermissionOption, SessionPermission as Mode, ShellCheckStatus,
};
use std::path::Path;

pub(crate) fn option(
    support: &SandboxSupport,
    mode: Mode,
    cwd: &Path,
    config: &ResolvedSandboxConfig,
    limits: bool,
    shell: Option<ShellCheckStatus>,
) -> PermissionOption {
    let result = match shell.filter(|_| !mode.is_unsandboxed()) {
        Some(ShellCheckStatus::IncompatibleMsys) => {
            Err(t!("core.err.msys_incompatible").into_owned())
        }
        Some(ShellCheckStatus::Incompatible) => Err(t!("core.err.shell_incompatible").into_owned()),
        Some(ShellCheckStatus::Failed) => Err(t!("core.err.shell_check_failed").into_owned()),
        _ => protections(support, mode, cwd, config, limits),
    };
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
    if !moc_shared::sandbox::HOST_MODES.contains(&mode) {
        return Err(t!("core.err.permission_unavailable").into_owned());
    }
    let network = config.shell_network();
    let supported = match network {
        ShellNetwork::Open => support.supports(mode),
        ShellNetwork::Off => support.offline_modes.contains(&mode),
        ShellNetwork::Loopback => support.loopback_modes.contains(&mode),
    };
    if !supported {
        return Err(support
            .workspace_failure(mode, network)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                t!("core.err.sandbox_missing", probe = network.probe_key(mode)).into_owned()
            }));
    }
    #[cfg(target_os = "linux")]
    if limits && let Some(error) = support.failure(super::linux::limits_key(mode)) {
        return Err(error.to_owned());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = limits;
    let mut features = Vec::new();
    match network {
        ShellNetwork::Open => {}
        ShellNetwork::Off => features.push("network_isolation"),
        ShellNetwork::Loopback => features.push("loopback_only"),
    }
    features.extend(["bash_guard", "restricted_writes"]);
    if mode == Mode::WorkspaceOnly {
        features.push("restricted_reads");
    }
    let overlay = mode == Mode::Workspace && config.overlay_home && support.home_overlay;
    if overlay {
        features.push("home_overlay");
    }
    #[cfg(target_os = "linux")]
    super::linux::validate_mounts(mode, cwd, config, overlay)?;
    #[cfg(any(target_os = "macos", windows))]
    {
        let policy = super::SandboxPolicy::new(
            mode,
            cwd.into(),
            config,
            &Default::default(),
            &Default::default(),
            None,
        );
        #[cfg(target_os = "macos")]
        super::macos::validate(&policy).map_err(|e| e.to_string())?;
        #[cfg(windows)]
        super::windows::validate(&policy).map_err(|e| e.to_string())?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let _ = cwd;
    let profile = support.profile(mode, network);
    if profile.writes {
        features.push("write_filter");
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
    fn only_confirmed_msys_denial_blocks_both_workspaces() {
        let mut support = SandboxSupport::full_only();
        support.modes.extend([Mode::Workspace, Mode::WorkspaceOnly]);
        let cfg = crate::sandbox::tests::config();
        let workspace = tempfile::tempdir().unwrap();
        let check = |mode, status| option(&support, mode, workspace.path(), &cfg, false, status);
        for mode in [Mode::Workspace, Mode::WorkspaceOnly] {
            let blocked = check(mode, Some(ShellCheckStatus::IncompatibleMsys));
            assert!(!check(mode, Some(ShellCheckStatus::Failed)).available);
            assert!(!check(mode, Some(ShellCheckStatus::Incompatible)).available);
            assert!(!blocked.available && blocked.protections.is_empty());
            assert!(blocked.reason.unwrap().contains("/doctor"));
            for status in [None, Some(ShellCheckStatus::Ready)] {
                let restored = check(mode, status);
                assert!(restored.available, "{restored:?}");
            }
        }
        for mode in [Mode::Full, Mode::Yolo] {
            assert_eq!(
                check(mode, Some(ShellCheckStatus::IncompatibleMsys)),
                check(mode, None)
            );
        }
    }

    #[test]
    fn network_failures_prefer_the_exact_probe_then_its_prerequisites() {
        let mut support = SandboxSupport::full_only();
        let mut cfg = crate::sandbox::tests::config();
        let check = |s: &SandboxSupport, c: &ResolvedSandboxConfig, mode| {
            option(s, mode, Path::new("/work"), c, false, None)
                .reason
                .unwrap()
        };
        support.failures = vec![
            ("backend".into(), "launcher not registered".into()),
            ("workspace".into(), "namespace denied".into()),
            ("workspace-offline".into(), "offline policy rejected".into()),
            ("workspace-only-loopback".into(), "bind denied".into()),
        ];
        for (network, external, normal, strict) in [
            (true, true, "namespace denied", "launcher not registered"),
            (true, false, "namespace denied", "bind denied"),
            (
                false,
                false,
                "offline policy rejected",
                "launcher not registered",
            ),
        ] {
            cfg.network = network;
            cfg.external_network = external;
            assert_eq!(check(&support, &cfg, Mode::Workspace), normal);
            assert_eq!(check(&support, &cfg, Mode::WorkspaceOnly), strict);
        }
    }

    #[test]
    fn workspace_reports_behavior_and_checks_the_selected_network_policy() {
        let mut support = SandboxSupport::full_only();
        support.workspace_runner = Some(super::super::SandboxRunner::Seatbelt);
        support.offline_modes.push(Mode::Workspace);
        support.policy_notes.push("sharing".into());
        let mut cfg = crate::sandbox::tests::config();
        let workspace = tempfile::tempdir().unwrap();
        let check = |s: &SandboxSupport, c: &ResolvedSandboxConfig| {
            option(s, Mode::Workspace, workspace.path(), c, false, None)
        };
        assert!(!check(&support, &cfg).available);
        cfg.network = false;
        let offline = check(&support, &cfg);
        assert!(offline.available, "{offline:?}");
        assert!(offline.protections.iter().any(|s| s == "restricted_writes"));
        assert!(!offline.protections.iter().any(|s| s == "sandbox-exec"));
        assert!(support.diagnostics().iter().any(|s| s == "sharing"));
        assert!(!support.diagnostics().join(" ").contains("sandbox-exec"));
        support.offline_modes.clear();
        support.modes.push(Mode::Workspace);
        assert!(!check(&support, &cfg).available);
        cfg.network = true;
        cfg.external_network = false;
        assert!(!check(&support, &cfg).available);
        support.loopback_modes.push(Mode::Workspace);
        assert!(
            check(&support, &cfg)
                .protections
                .iter()
                .any(|s| s == "loopback_only")
        );
        let loopback = crate::sandbox::ShellNetwork::Loopback;
        support.pty_modes.push((Mode::Workspace, loopback));
        support.nested_workspace = Some(Err("nested probe failed".into()));
        let report = support.diagnostics().join("\n");
        assert!(report.contains("nested probe failed"));
        assert!(report.contains(&format!("workspace ({})", loopback.label())));
        assert!(check(&support, &cfg).available);
        cfg.network = false;
        assert!(!check(&support, &cfg).available);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn optional_filters_never_replace_the_workspace() {
        let mut support = SandboxSupport::full_only();
        let cfg = crate::sandbox::tests::config();
        let check = |s: &SandboxSupport, m| option(s, m, Path::new("/work"), &cfg, false, None);
        support.landlock_abi = 9;
        assert!(!check(&support, Mode::Workspace).available);
        support.modes.extend([Mode::Workspace, Mode::WorkspaceOnly]);
        for abi in [0, 2, 3, 6, 9] {
            support.profiles.clear();
            support.record(Mode::Workspace, ShellNetwork::Open, abi);
            support.record(Mode::WorkspaceOnly, ShellNetwork::Open, abi);
            let normal = check(&support, Mode::Workspace);
            assert!(normal.available);
            assert!(!normal.protections.iter().any(|s| s == "signals"));
            let strict = check(&support, Mode::WorkspaceOnly);
            assert!(strict.available);
            let flags = strict.protections;
            assert_eq!(flags.iter().any(|s| s == "write_filter"), abi >= 3);
            assert_eq!(flags.iter().any(|s| s == "abstract_socket"), abi >= 6);
            assert_eq!(flags.iter().any(|s| s == "pathname_socket"), abi >= 9);
        }
    }
}
