//! 只在启动、切换工作区/权限及保存设置后异步检测，不阻塞输入或覆盖待答请求。
use super::{App, AppEvent, EmbeddedConnection, Modal};
use moc_protocol::{SessionPermission, ShellCheck, ShellCheckParams, ShellCheckStatus};

#[derive(Default)]
pub(super) struct Checks {
    target: Option<(String, Option<SessionPermission>)>,
    generation: u64,
}

impl Checks {
    pub(super) fn invalidate(&mut self) {
        self.target = None;
    }

    pub(super) fn tick(&mut self, app: &mut App, connection: &EmbeddedConnection) -> bool {
        if !cfg!(windows) {
            return false;
        }
        let (cwd, mode) = app
            .session
            .as_ref()
            .map_or((app.startup_cwd.as_str(), None), |s| {
                (s.cwd.as_str(), Some(s.permission))
            });
        let refresh = std::mem::take(&mut app.doctor_requested);
        if refresh
            || !self
                .target
                .as_ref()
                .is_some_and(|(dir, m)| dir == cwd && *m == mode)
        {
            self.generation += 1;
            self.target = Some((cwd.to_owned(), mode));
            app.shell_report = None;
            let generation = self.generation;
            let events = app.events.clone();
            let client = connection.client.clone();
            let params = ShellCheckParams {
                cwd: (!cwd.is_empty()).then(|| cwd.to_owned()),
                mode,
                notify: !refresh,
                refresh,
            };
            moc_shared::task::spawn(async move {
                let report = client
                    .call::<ShellCheck>(params)
                    .await
                    .ok()
                    .and_then(|result| result.report);
                let _ = events.send(AppEvent::ShellChecked {
                    generation,
                    report,
                    refresh,
                });
            });
            if matches!(app.modal, Some(Modal::ShellWarning)) {
                app.set_modal(None);
                return true;
            }
        }
        show_pending(app)
    }

    pub(super) fn accept(
        &self,
        app: &mut App,
        generation: u64,
        report: Option<moc_protocol::ShellReport>,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        app.shell_report = report;
        true
    }
}

pub(super) fn show_pending(app: &mut App) -> bool {
    if app.modal.is_some()
        || app.settings.is_some()
        || (app.permission_menu.is_some() && app.pending_permission.is_none())
        || app.prompt_running
    {
        return false;
    }
    if let Some(report) = &mut app.shell_report
        && matches!(
            report.status,
            ShellCheckStatus::IncompatibleMsys | ShellCheckStatus::Incompatible
        )
        && std::mem::take(&mut report.show_prompt)
    {
        // 默认工作区不可用时，先给出修复入口，不把仅剩的 Full 菜单挡在提醒前面。
        app.permission_menu = None;
        app.set_modal(Some(Modal::ShellWarning));
        return true;
    }
    false
}
