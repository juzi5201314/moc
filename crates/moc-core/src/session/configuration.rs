use super::SessionTable;
use super::entries::{Entry, EntryPayload};
use super::sanitize_title;
use crate::error::CoreError;
use moc_i18n::t;
use moc_protocol::methods::GrillDecision;
use moc_protocol::methods::GrillIntensity;
use moc_protocol::methods::SessionAutonomy;
use moc_protocol::methods::SessionEngine;
use moc_protocol::methods::SessionInfo;
use moc_protocol::methods::SessionPermission;
use moc_protocol::methods::SessionRenameParams;

impl SessionTable {
    /// 改名，并追加一条可重放的标题事件。
    pub async fn rename(
        &self,
        session_id: &str,
        params: SessionRenameParams,
    ) -> Result<SessionInfo, CoreError> {
        if params.session_id != session_id {
            return Err(CoreError::Session(
                t!("core.err.session_id_mismatch").into_owned(),
            ));
        }
        let record = self.get(session_id).await?;
        self.append_title(session_id, &params.title).await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    pub(crate) async fn append_title(
        &self,
        session_id: &str,
        title: &str,
    ) -> Result<Entry, CoreError> {
        let title = sanitize_title(title);
        if title.is_empty() {
            return Err(CoreError::Session(t!("core.err.title_empty").into_owned()));
        }
        self.append(
            session_id,
            EntryPayload::TitleChange {
                title,
                provisional: false,
                automatic: false,
            },
        )
        .await
    }

    /// 记录会话引擎的变更。
    ///
    /// 引擎是会话级属性：transcript 里每一种引擎的工具调用形态不同，混排会让
    /// 模型模仿已失效的调用格式，所以一旦会话跑过用户提示（`prompt_sequence > 0`
    /// 即 [`SessionInfo::engine_locked`]）就拒绝一切引擎切换；回退到空白后自然解锁。
    pub async fn set_engine(
        &self,
        session_id: &str,
        engine: SessionEngine,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        let plan_active = {
            let state = record.state.lock().await;
            if state.prompt_sequence > 0 && engine != state.engine {
                return Err(CoreError::Session(
                    t!("core.err.engine_locked_history").into_owned(),
                ));
            }
            state.plan_active
        };
        self.append(
            session_id,
            EntryPayload::EngineChange {
                engine,
                plan_active,
            },
        )
        .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 记录会话自主程度的变更。
    ///
    /// 自主程度随时可改：它只影响之后确认由谁应答，不改动工具表与历史，
    /// 所以不受引擎锁定限制。
    pub async fn set_autonomy(
        &self,
        session_id: &str,
        autonomy: SessionAutonomy,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        self.append(session_id, EntryPayload::AutonomyChange { autonomy })
            .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 记录 plan 模式的进入或退出。
    pub async fn set_plan_active(
        &self,
        session_id: &str,
        active: bool,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        self.append(session_id, EntryPayload::PlanMode { active })
            .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 记录 Plan 模式下的 Grill 访谈强度变更。
    pub async fn set_grill(
        &self,
        session_id: &str,
        intensity: GrillIntensity,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        self.append(session_id, EntryPayload::GrillChange { intensity })
            .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 记录当前 Plan 周期内的访谈决策短签快照。
    pub async fn set_grill_decisions(
        &self,
        session_id: &str,
        decisions: Vec<GrillDecision>,
    ) -> Result<(), CoreError> {
        self.append(session_id, EntryPayload::GrillDecisions { decisions })
            .await?;
        Ok(())
    }

    /// 记录会话执行权限的变更。
    pub async fn set_permission(
        &self,
        session_id: &str,
        permission: SessionPermission,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        self.append(session_id, EntryPayload::PermissionChange { permission })
            .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 记录会话模型的变更，并清除旧模型专用的回放数据。
    pub async fn set_model(
        &self,
        session_id: &str,
        model: String,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        self.append(session_id, EntryPayload::ModelChange { model })
            .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 记录会话 Fast Mode 开关的变更。
    pub async fn set_fast_mode(
        &self,
        session_id: &str,
        enabled: bool,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        self.append(session_id, EntryPayload::FastModeChange { enabled })
            .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 更新会话的工作目录与受管工作树状态，并追加可重放的 `WorktreeChange` 记录。
    pub async fn update_worktree(
        &self,
        session_id: &str,
        cwd: String,
        worktree: Option<moc_protocol::SessionWorktreeMeta>,
    ) -> Result<SessionInfo, CoreError> {
        let record = self.get(session_id).await?;
        self.append(session_id, EntryPayload::WorktreeChange { cwd, worktree })
            .await?;
        let mut session = record.state.lock().await.session_info();
        session.lock = self.external_lock(session_id, &record);
        Ok(session)
    }

    /// 持久化一条疑似降智提醒（首次命中或同波升级证据）。
    pub async fn record_degradation_notice(
        &self,
        session_id: &str,
        notice: moc_protocol::DegradationNoticeInfo,
    ) -> Result<(String, u64), CoreError> {
        let entry = self
            .append(
                session_id,
                EntryPayload::DegradationNotice {
                    notice: Box::new(notice),
                },
            )
            .await?;
        Ok((entry.id().to_owned(), entry.at_ms()))
    }

    /// 持久化静音某一波疑似降智提醒；已静音时幂等返回 `false`。
    pub async fn dismiss_degradation(
        &self,
        session_id: &str,
        wave_id: &str,
    ) -> Result<bool, CoreError> {
        let record = self.get(session_id).await?;
        let already = record
            .state
            .lock()
            .await
            .dismissed_degradation_waves
            .contains(wave_id);
        if already {
            return Ok(false);
        }
        self.append(
            session_id,
            EntryPayload::DegradationDismiss {
                wave_id: wave_id.to_owned(),
            },
        )
        .await?;
        Ok(true)
    }
}
