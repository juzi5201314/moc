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
        if !self
            .target
            .as_ref()
            .is_some_and(|(dir, m)| dir == cwd && *m == mode)
        {
            self.generation += 1;
            self.target = Some((cwd.to_owned(), mode));
            app.shell_report = None;
            if !mode.is_some_and(SessionPermission::is_unsandboxed) {
                let generation = self.generation;
                let events = app.events.clone();
                let client = connection.client.clone();
                let params = ShellCheckParams {
                    cwd: (!cwd.is_empty()).then(|| cwd.to_owned()),
                    mode,
                    notify: true,
                };
                moc_shared::task::spawn(async move {
                    if let Ok(result) = client.call::<ShellCheck>(params).await {
                        let _ = events.send(AppEvent::ShellChecked {
                            generation,
                            report: result.report,
                        });
                    }
                });
            }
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
    ) {
        if self.generation == generation {
            app.shell_report = report;
        }
    }
}

pub(super) fn show_pending(app: &mut App) -> bool {
    if app.modal.is_some()
        || app.settings.is_some()
        || app.permission_menu.is_some()
        || app.prompt_running
    {
        return false;
    }
    if let Some(report) = &mut app.shell_report
        && report.status == ShellCheckStatus::IncompatibleMsys
        && std::mem::take(&mut report.show_prompt)
    {
        app.set_modal(Some(Modal::ShellWarning));
        return true;
    }
    false
}
