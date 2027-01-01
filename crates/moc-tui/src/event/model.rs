//! 模型选择与思考等级切换。

use moc_i18n::t;

use crate::app::App;
use crate::protocol::AppEvent;
use crate::protocol::EmbeddedConnection;
use moc_protocol::SessionModelOverflowAction;
use moc_protocol::SessionNewParams;
use moc_protocol::SessionSetFastMode;
use moc_protocol::SessionSetFastModeParams;
use moc_protocol::SessionSetModel;
use moc_protocol::SessionSetModelParams;

fn refuse_read_only(app: &mut App) -> bool {
    if !app.read_only {
        return false;
    }
    if let Some(crate::modal::Modal::Model { picker, detail, .. }) = app.modal.as_mut() {
        picker.loading = false;
        picker.error = Some(t!("tui.status.read_only").into_owned());
        detail.pending = None;
    }
    app.set_notice(t!("tui.queue.read_only"));
    true
}

/// Fusion 组合的应用：两侧已齐时，规范组合串等于 `current` 就关闭选择器（返回 `true`），
/// 否则置 loading 并延后发起 `session/set_model`。调用方先处理两侧有空的情况。
pub(super) fn apply_fusion_pick(
    picker: &mut crate::modal::PickerState,
    fusion: &crate::modal::FusionDraft,
    current: &str,
    session_id: &Option<String>,
    session_apply: &mut Option<(Option<String>, String)>,
) -> bool {
    let selector = crate::modal::fusion_selector(&fusion.lead, &fusion.sidekick);
    if selector == current {
        true
    } else {
        picker.loading = true;
        picker.error = None;
        *session_apply = Some((session_id.clone(), selector));
        false
    }
}

/// `session/set_model` 的异步发起：普通模型与 Fusion 组合的应用共用；
/// 需要压缩时照旧走 `ModelSwitchConfirm` 确认流。
pub(super) fn request_session_model(
    app: &mut App,
    connection: &EmbeddedConnection,
    session_id: Option<String>,
    selector: String,
) {
    if refuse_read_only(app) {
        return;
    }
    let Some(session_id) = session_id else {
        let client = connection.client.clone();
        let events = app.events.clone();
        let cwd = app.startup_cwd.clone();
        let engine = app.startup_engine;
        let plan_active = app.startup_plan;
        let yolo = app.preferences.yolo;
        app.permission_generation += 1;
        let generation = app.permission_generation;
        moc_shared::task::spawn(async move {
            let mut params = SessionNewParams {
                cwd: Some(cwd),
                model: Some(selector),
                engine,
                plan_active,
                ..Default::default()
            };
            let query = moc_protocol::SessionPermissionOptionsParams {
                cwd: params.cwd.clone(),
                session_id: None,
            };
            let options = match client
                .call::<moc_protocol::SessionPermissionOptions>(query)
                .await
            {
                Ok(options) => options,
                Err(error) => {
                    let _ = events.send(AppEvent::Notice(error.to_string()));
                    return;
                }
            };
            if !options.available(options.opening_mode()) {
                let _ = events.send(AppEvent::ChooseInitialPermission {
                    generation,
                    params,
                    options,
                });
                return;
            }
            params.permission = Some(
                if yolo && options.default_mode == moc_protocol::SessionPermission::Full {
                    moc_protocol::SessionPermission::Yolo
                } else {
                    options.opening_mode()
                },
            );
            params.policy_version = Some(options.version);
            match crate::protocol::new_session(&client, yolo, params).await {
                Ok(session) => {
                    let _ =
                        super::bootstrap::attach_and_notify(&client, &events, &session.id, false)
                            .await;
                    let _ = events.send(AppEvent::Loaded(
                        session,
                        0,
                        Vec::new(),
                        false,
                        None,
                        Vec::new(),
                        false,
                        None,
                    ));
                }
                Err(error) => {
                    let _ = events.send(AppEvent::Notice(
                        t!("tui.event.create_failed_fmt", err = error.to_string()).into_owned(),
                    ));
                }
            }
        });
        app.set_modal(None);
        return;
    };
    app.inflight_session_ops.insert(session_id.clone());
    let client = connection.client.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        let outcome = client
            .call::<SessionSetModel>(SessionSetModelParams {
                session_id: session_id.clone(),
                selector: selector.clone(),
                overflow: SessionModelOverflowAction::Ask,
            })
            .await;
        let _ = events.send(match outcome {
            Ok(result) => match result.overflow {
                Some(overflow) => AppEvent::ModelSwitchConfirm {
                    session_id,
                    selector,
                    overflow,
                },
                None => AppEvent::SessionControlSettled {
                    session_id,
                    notice: None,
                    result: Ok(result.compaction_error),
                },
            },
            Err(error) => AppEvent::SessionControlSettled {
                session_id,
                notice: None,
                result: Err(
                    t!("tui.event.model_switch_failed_fmt", err = error.to_string()).into_owned(),
                ),
            },
        });
    });
}

/// 按当前模型声明的思考等级循环切换。
pub(super) fn cycle_thinking_level(app: &mut App, connection: &EmbeddedConnection) {
    if refuse_read_only(app) {
        return;
    }
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session").into_owned());
        return;
    };
    // Fusion 会话只切换 Lead 的等级。先匹配完整模型 ID，兼容带冒号的名称。
    let (lead, sidekick) = crate::modal::parse_fusion(&session.model)
        .map_or((session.model.as_str(), None), |(lead, sidekick)| {
            (lead, Some(sidekick))
        });
    let (base, _) = lead.rsplit_once(':').unwrap_or((lead, ""));
    let Some(model) = app
        .models
        .iter()
        .filter(|model| model.id == lead || model.id == base)
        .max_by_key(|model| model.id.len())
    else {
        return;
    };
    let levels = match &model.thinking_levels {
        Some(levels) => levels,
        None => &crate::modal::default_levels(),
    };
    if levels.len() < 2 {
        return;
    }
    let current = lead[model.id.len()..]
        .strip_prefix(':')
        .unwrap_or(&levels[0]);
    let index = levels
        .iter()
        .position(|level| level == current)
        .map_or(0, |i| (i + 1) % levels.len());
    let next = levels[index].clone();
    let lead = format!("{}:{next}", model.id);
    let selector = match sidekick {
        Some(sidekick) => crate::modal::fusion_selector(&lead, sidekick),
        None => lead,
    };
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    app.inflight_session_ops.insert(session_id.clone());
    moc_shared::task::spawn(async move {
        let outcome = client
            .call::<SessionSetModel>(SessionSetModelParams {
                session_id: session_id.clone(),
                selector,
                overflow: SessionModelOverflowAction::Switch,
            })
            .await;
        let _ = events.send(match outcome {
            Ok(_) => AppEvent::SessionControlSettled {
                session_id,
                notice: Some(t!("tui.event.thinking_level_fmt", level = next).into_owned()),
                result: Ok(None),
            },
            Err(error) => AppEvent::SessionControlSettled {
                session_id,
                notice: None,
                result: Err(
                    t!("tui.event.thinking_failed_fmt", err = error.to_string()).into_owned()
                ),
            },
        });
    });
}

/// 请求 core 切换会话 Fast Mode；生效后由 `SessionUpdate::FastModeChanged` 写回。
pub(super) fn set_fast_mode(app: &mut App, connection: &EmbeddedConnection, enabled: bool) {
    if refuse_read_only(app) {
        return;
    }
    let Some(session) = app.session.as_ref() else {
        app.set_notice(t!("tui.common.no_session").into_owned());
        return;
    };
    let client = connection.client.clone();
    let session_id = session.id.clone();
    let events = app.events.clone();
    moc_shared::task::spawn(async move {
        if let Err(error) = client
            .call::<SessionSetFastMode>(SessionSetFastModeParams {
                session_id,
                enabled,
            })
            .await
        {
            let _ = events.send(AppEvent::Notice(
                t!("tui.event.fast_mode_failed_fmt", err = error.to_string()).into_owned(),
            ));
        }
    });
}
